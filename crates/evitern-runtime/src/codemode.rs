use crate::lsp_client::LspMux;
use crate::patch_tx::{self as ptx, ShadowOverlay};
use crate::process::{
    DEFAULT_TOOL_MAX_BYTES, DEFAULT_TOOL_MAX_LINES, DeadlineWatch, compact_tool_output,
    read_confined_regular_bytes,
};
use crate::repo_map as rm;
use crate::sandbox::{PreparedSandboxPaths, SandboxLease};
use crate::swarm_exec::SwarmExecutionOutcome;
pub use evitern_core::CODEMODE_TYPED_STUBS;
use evitern_core::*;
#[cfg(feature = "codemode")]
use rquickjs::{CatchResultExt as _, Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
#[cfg(feature = "codemode")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

const MAX_READ_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BATCH_FILES: usize = 128;
const MAX_BATCH_TOTAL_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "codemode")]
const MAX_CONSOLE_LINES: usize = 1_024;
#[cfg(feature = "codemode")]
const MAX_CONSOLE_BYTES: usize = 1024 * 1024;
#[cfg(feature = "codemode")]
const MAX_CONSOLE_LINE_BYTES: usize = 16 * 1024;
const MAX_GREP_WALK_FILES: usize = 32_768;

const HERMETIC_EGRESS_MSG: &str =
    "hermetic air-gap: outbound network and external cache access are forbidden";

const BUILTIN_WIRE_TOOLS: &[&str] = &[
    "read_file",
    "read_files_batch",
    "write_file",
    "edit_block",
    "edit_anchored",
    "tx_patch",
    "run_cmd",
    "list_files",
    "grep_batch",
    "repo_map",
    "query_repo_memory",
    "diagnostics",
    "search_tools",
    "compact_now",
    "zoom",
    "recall_history",
    "call_mcp",
    "spawn_swarm",
    "models_classify",
    "models_extract",
    "lsp_definition",
    "lsp_references",
    "lsp_hover_type",
    "lsp_diagnostics",
];

type ToolErr = (&'static str, String);
type ToolOut<T> = std::result::Result<T, ToolErr>;
type ToolRes = ToolOut<Value>;
type StagedEdit = (
    PathBuf,
    String,
    String,
    usize,
    usize,
    &'static str,
    bool,
    bool,
);
type StagedMap = BTreeMap<String, StagedEdit>;
type CasItem<'a> = (&'a str, Option<&'a [u8]>, &'a [u8]);
type Eff<'a> = (Option<&'a str>, &'a mut bool);
type CancelCtx<'a> = (Option<&'a tokio::sync::watch::Receiver<bool>>, Option<u64>);
type McpInvokeFn = dyn Fn(&str, &str, Value) -> Result<Value> + Send + Sync;

pub type SwarmInvoker =
    Arc<dyn Fn(Vec<SubagentRequest>, usize) -> Result<SwarmExecutionOutcome> + Send + Sync>;

#[cold]
#[inline(never)]
fn tool_err(code: &'static str, msg: impl Into<String>) -> ToolErr {
    (code, msg.into())
}

#[cold]
#[inline(never)]
fn hermetic_blocked() -> ToolErr {
    ("EGRESS_BLOCKED", HERMETIC_EGRESS_MSG.into())
}

#[derive(Debug, Clone)]
pub struct CodemodeConfig {
    pub workspace_root: PathBuf,
    pub write_paths: Vec<String>,
    pub host_cmd_timeout_cap_s: u64,
    pub vm_memory_limit_bytes: usize,
    pub script_timeout_ms: u64,
    pub hermetic: bool,
}

impl CodemodeConfig {
    pub fn for_workspace(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            write_paths: vec!["*".into()],
            host_cmd_timeout_cap_s: 86_400,
            vm_memory_limit_bytes: 64 * 1024 * 1024,
            script_timeout_ms: 60_000,
            hermetic: false,
        }
    }

    pub fn for_solver(workspace_root: PathBuf, hermetic: bool) -> Self {
        Self::for_workspace(workspace_root).with_hermetic(hermetic)
    }

    pub fn with_hermetic(mut self, hermetic: bool) -> Self {
        self.hermetic = hermetic;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodemodeResult {
    pub ok: bool,
    pub value: Value,
    pub console_lines: Vec<String>,
    pub wall_ms: u64,
    #[serde(default)]
    pub compact_requested: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inner_ops: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub inner_errors: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_error: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cas_commits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compile_ok: Option<bool>,
}

impl CodemodeResult {
    pub fn effective_ok(&self) -> bool {
        self.ok && self.inner_errors == 0
    }
}

fn rt_err(p: &str, e: impl std::fmt::Display) -> EviternError {
    EviternError::Runtime(format!("{p}: {e}"))
}
fn bg_rt_handle() -> Result<tokio::runtime::Handle> {
    static RT: OnceLock<std::result::Result<tokio::runtime::Handle, String>> = OnceLock::new();
    let res = RT.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("evitern-codemode-rt".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => {
                        let _ = tx.send(Ok(rt.handle().clone()));
                        rt.block_on(std::future::pending::<()>());
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?
    });
    res.clone().map_err(|e| rt_err("codemode bg runtime", e))
}

fn run_async<F>(f: F) -> Result<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (handle, (tx, rx)) = (bg_rt_handle()?, std::sync::mpsc::sync_channel(1));
    handle.spawn(async move {
        let _ = tx.send(f.await);
    });
    rx.recv().map_err(|e| rt_err("codemode async recv", e))
}

fn vstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn req_s<'a>(v: &'a Value, k: &str) -> ToolOut<&'a str> {
    vstr(v, k).ok_or_else(|| tool_err("missing_arg", format!("{k} required")))
}

fn read_file_bounded(path: &Path, max_bytes: u64) -> ToolOut<String> {
    let f = std::fs::File::open(path).map_err(|e| tool_err("io_error", e.to_string()))?;
    if f.metadata().is_ok_and(|md| md.len() > max_bytes) {
        return Err(tool_err(
            "file_too_large",
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    let mut buf = Vec::new();
    f.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| tool_err("io_error", e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(tool_err(
            "file_too_large",
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    String::from_utf8(buf).map_err(|e| tool_err("io_error", e.to_string()))
}

#[derive(Clone)]
pub struct McpInvoker(Arc<McpInvokeFn>);

impl std::fmt::Debug for McpInvoker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("McpInvoker").field(&"<fn>").finish()
    }
}

impl McpInvoker {
    pub fn new<F: Fn(&str, &str, Value) -> Result<Value> + Send + Sync + 'static>(f: F) -> Self {
        Self(Arc::new(f))
    }

    pub fn invoke(&self, server: &str, name: &str, args: Value) -> Result<Value> {
        (self.0)(server, name, args)
    }
}

#[derive(Default)]
struct EvalFlags {
    compact_requested: Cell<bool>,
    inner_ops: std::cell::RefCell<Vec<String>>,
    inner_errors: Cell<usize>,
    first_error: std::cell::RefCell<Option<(String, String)>>,
    cas_commits: std::cell::RefCell<Vec<String>>,
    last_compile_ok: Cell<Option<bool>>,
}

struct HostCtx {
    cws: PathBuf,
    allow: Vec<String>,
    cap: u64,
    sc: SecretScrubber,
    reg: McpRegistry,
    mcp: Option<McpInvoker>,
    swarm: std::sync::Mutex<Option<SwarmInvoker>>,
    prompt_fps: Vec<String>,
    ledger_path: Option<PathBuf>,
    ledger: std::sync::Mutex<Option<DurableStepLedger>>,
    sandbox_enabled: bool,
    hermetic: bool,
    sandbox_lease: Option<SandboxLease>,
    sandbox_prep: OnceLock<PreparedSandboxPaths>,
    ws_cache: Arc<std::sync::Mutex<rm::WorkspaceCache>>,
    lsp: std::sync::Mutex<LspMux>,
    session_id: String,
    swarm_board: Option<(
        crate::swarm_exec::SwarmBoard,
        String,
        std::sync::atomic::AtomicUsize,
    )>,
}

fn is_mutating_op(op: &str) -> bool {
    matches!(
        op,
        "write_file"
            | "edit_block"
            | "edit_anchored"
            | "tx_patch"
            | "run_cmd"
            | "diagnostics"
            | "call_mcp"
            | "spawn_swarm"
    )
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    matches!(h.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

fn has_external_url(cmd: &str) -> bool {
    let low = cmd.to_ascii_lowercase();
    for scheme in ["http://", "https://", "ftp://", "ws://", "wss://", "ssh://"] {
        let mut rest = low.as_str();
        while let Some(pos) = rest.find(scheme) {
            let after = &rest[pos + scheme.len()..];
            let end = after
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '/' | '\\' | '?' | '#' | '"' | '\'' | ')' | ']' | ',' | ';' | '>' | '<'
                        )
                })
                .unwrap_or(after.len());
            let authority = &after[..end];
            let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let host = if let Some(b) = host_port.strip_prefix('[') {
                b.split(']')
                    .next()
                    .map_or(host_port, |ip| if ip == "::1" { "[::1]" } else { ip })
            } else {
                host_port.split(':').next().unwrap_or(host_port)
            };
            if scheme == "ssh://" || !is_loopback_host(host) {
                return true;
            }
            rest = &after[end..];
        }
    }
    false
}

fn cmd_token_basename(raw: &str) -> String {
    let cleaned =
        raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '(' | ')' | '{' | '}' | '$'));
    let unq: String = cleaned
        .chars()
        .filter(|&c| !matches!(c, '"' | '\''))
        .collect();
    let base = unq
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&unq)
        .to_ascii_lowercase();
    for suf in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stem) = base.strip_suffix(suf) {
            return stem.to_owned();
        }
    }
    base
}

fn is_env_assign(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn references_external_workspace(cws: &Path, low: &str) -> bool {
    let cws_norm = cws
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if cws_norm.starts_with("/workspace") {
        return false;
    }
    let bytes = low.as_bytes();
    let needle = "/workspace";
    let mut off = 0;
    while let Some(rel) = low[off..].find(needle) {
        let pos = off + rel;
        let prev_ok = pos == 0
            || matches!(
                bytes[pos - 1],
                b' ' | b'\t'
                    | b'\n'
                    | b'\r'
                    | b'"'
                    | b'\''
                    | b'='
                    | b':'
                    | b'('
                    | b';'
                    | b'|'
                    | b'&'
            );
        let end = pos + needle.len();
        let next_ok = end == bytes.len()
            || matches!(
                bytes[end],
                b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b')' | b';' | b'|' | b'&'
            );
        if prev_ok && next_ok {
            return true;
        }
        off = pos + needle.len();
    }
    false
}

fn escapes_workspace_root(tok: &str) -> bool {
    let mut depth = 0i32;
    for seg in tok.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => depth += 1,
        }
    }
    false
}

fn token_is_host_escape_path(raw: &str, cws_norm: &str) -> bool {
    const FORBIDDEN_DIRS: &[&str] = &[
        "/tmp",
        "/var/tmp",
        "/root",
        "/home",
        "/users",
        "/mnt",
        "/proc",
        "/sys",
        "/etc",
        "/opt",
        "/var",
        "/srv",
        "/media",
        "c:/users",
        "c:/windows",
        "c:/programdata",
        "c:/temp",
        "/c/users",
        "/c/windows",
        "/c/programdata",
        "/c/temp",
    ];
    let mut trimmed = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
    for pfx in ["2>>", "1>>", "2>", "1>", ">>", ">", "<"] {
        if let Some(rest) = trimmed.strip_prefix(pfx) {
            trimmed = rest;
            break;
        }
    }
    if trimmed.is_empty() {
        return false;
    }
    let norm = trimmed.replace('\\', "/");
    let low = norm.to_ascii_lowercase();
    if matches!(low.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr") {
        return false;
    }
    if escapes_workspace_root(&low) {
        return true;
    }
    if !cws_norm.is_empty()
        && (low == cws_norm
            || low
                .strip_prefix(cws_norm)
                .is_some_and(|r| r.starts_with('/')))
    {
        return false;
    }
    if low == "/"
        || low == "~"
        || low.starts_with("~/")
        || escapes_workspace_root(&low)
        || FORBIDDEN_DIRS
            .iter()
            .any(|&d| low == d || low.strip_prefix(d).is_some_and(|r| r.starts_with('/')))
    {
        return true;
    }
    false
}

fn has_hermetic_host_escape(cws: &Path, cmd: &str, low: &str) -> bool {
    if low.contains("$home")
        || low.contains("${home}")
        || low.contains("%userprofile%")
        || low.contains("%appdata%")
        || low.contains("%localappdata%")
        || low.contains("%temp%")
        || low.contains("%tmp%")
        || low.contains("*hidden*")
    {
        return true;
    }
    let raw_cws = cws.to_string_lossy().replace('\\', "/");
    let cws_norm = raw_cws
        .strip_prefix("//?/")
        .unwrap_or(&raw_cws)
        .trim_end_matches('/')
        .to_ascii_lowercase();
    for seg in crate::tools::split_shell_segments(cmd, true) {
        let mut is_find = false;
        for w in seg.split_whitespace() {
            let base = cmd_token_basename(w);
            if base == "find" {
                is_find = true;
            }
            if is_find && w.to_ascii_lowercase().contains(".patch") {
                return true;
            }
            if token_is_host_escape_path(w, &cws_norm) {
                return true;
            }
            if let Some((_, rhs)) = w.split_once('=')
                && token_is_host_escape_path(rhs, &cws_norm)
            {
                return true;
            }
        }
    }
    false
}

pub fn check_hermetic_cmd_str(cmd_s: &str) -> std::result::Result<(), &'static str> {
    check_hermetic_cmd_in_ws(Path::new(""), cmd_s).map_err(|_| HERMETIC_EGRESS_MSG)
}

pub(crate) fn check_hermetic_cmd_in_ws(cws: &Path, cmd: &str) -> ToolOut<()> {
    const UNAMBIGUOUS_NET_BINS: &[&str] = &[
        "curl",
        "wget",
        "invoke-webrequest",
        "invoke-restmethod",
        "ncat",
        "netcat",
        "socat",
        "sftp",
        "bitsadmin",
        "certutil",
    ];
    const CTX_NET_BINS: &[&str] = &[
        "iwr", "irm", "ssh", "scp", "nc", "gh", "hub", "ftp", "telnet", "rsync",
    ];
    const WRAPPER_BINS: &[&str] = &[
        "env", "sudo", "timeout", "xargs", "nohup", "nice", "time", "exec", "command", "start",
        "call",
    ];
    const SHELL_BINS: &[&str] = &["sh", "bash", "zsh", "dash", "cmd", "pwsh", "powershell"];
    const SCRIPT_BINS: &[&str] = &[
        "python",
        "python3",
        "py",
        "pythonw",
        "node",
        "deno",
        "bun",
        "perl",
        "ruby",
        "php",
        "pwsh",
        "powershell",
    ];
    const SCRIPT_NET_PATS: &[&str] = &[
        "urllib",
        "requests",
        "http.client",
        "httplib",
        "httpx",
        "aiohttp",
        "import socket",
        "from socket",
        "socket.socket",
        "socket.create_connection",
        "xmlrpc",
        "ftplib",
        "smtplib",
        "net.webclient",
        "system.net.http",
        "httpclient",
        "fetch(",
        "require('http",
        "require(\"http",
        "require('https",
        "require(\"https",
        "require('net",
        "require(\"net",
        "net::http",
    ];

    if has_external_url(cmd) {
        return Err(hermetic_blocked());
    }
    let low = cmd.to_ascii_lowercase();
    if low.contains("gomodcache")
        || low.contains("/pkg/mod")
        || low.contains("\\pkg\\mod")
        || references_external_workspace(cws, &low)
        || has_hermetic_host_escape(cws, cmd, &low)
    {
        return Err(hermetic_blocked());
    }

    let mut has_script_runtime = false;
    for seg in crate::tools::split_shell_segments(cmd, true) {
        let words: Vec<&str> = seg.split_whitespace().collect();
        let mut at_cmd_pos = true;
        let mut prev_cmd = String::new();
        let mut prev_arg = String::new();
        for &w in &words {
            let clean = w.trim_matches(|c: char| matches!(c, '"' | '\'' | '$'));
            let base = cmd_token_basename(w);
            if UNAMBIGUOUS_NET_BINS.contains(&base.as_str()) {
                return Err(hermetic_blocked());
            }
            if SCRIPT_BINS.contains(&base.as_str()) {
                has_script_runtime = true;
            }
            if at_cmd_pos {
                if clean.is_empty() || is_env_assign(clean) {
                    continue;
                }
                if CTX_NET_BINS.contains(&base.as_str()) {
                    return Err(hermetic_blocked());
                }
                if WRAPPER_BINS.contains(&base.as_str()) {
                    continue;
                }
                prev_cmd = base;
                prev_arg.clear();
                at_cmd_pos = false;
            } else {
                let low_arg = clean.to_ascii_lowercase();
                if SHELL_BINS.contains(&prev_cmd.as_str())
                    && matches!(
                        prev_arg.as_str(),
                        "-c" | "-lc" | "/c" | "-command" | "-encodedcommand" | "-enc"
                    )
                {
                    if base.is_empty()
                        || is_env_assign(clean)
                        || WRAPPER_BINS.contains(&base.as_str())
                    {
                        continue;
                    }
                    if CTX_NET_BINS.contains(&base.as_str()) {
                        return Err(hermetic_blocked());
                    }
                    prev_cmd = base.clone();
                } else if (prev_cmd == "git"
                    && matches!(
                        low_arg.as_str(),
                        "clone" | "fetch" | "pull" | "push" | "ls-remote"
                    ))
                    || (prev_cmd == "go"
                        && (matches!(low_arg.as_str(), "get" | "install")
                            || (prev_arg == "mod" && low_arg == "download")))
                {
                    return Err(hermetic_blocked());
                }
                prev_arg = low_arg;
            }
        }
    }
    if has_script_runtime && SCRIPT_NET_PATS.iter().any(|p| low.contains(p)) {
        return Err(hermetic_blocked());
    }
    Ok(())
}

impl HostCtx {
    fn with_ledger<T>(&self, f: impl FnOnce(&mut DurableStepLedger) -> ToolOut<T>) -> ToolOut<T> {
        let lp = self
            .ledger_path
            .as_ref()
            .ok_or_else(|| tool_err("ledger_unconfigured", "no ledger path configured"))?;
        let mut guard = self
            .ledger
            .lock()
            .map_err(|_| tool_err("ledger_error", "ledger lock poisoned"))?;
        if guard.is_none() {
            *guard = Some(
                DurableStepLedger::open(lp).map_err(|e| tool_err("ledger_error", e.to_string()))?,
            );
        }
        let l = guard
            .as_mut()
            .ok_or_else(|| tool_err("ledger_error", "ledger uninitialized"))?;
        f(l)
    }

    fn invalidate_cache(&self, rel: &str) {
        if let Ok(mut c) = self.ws_cache.lock() {
            c.invalidate(rel);
        }
    }

    fn take_ws_cache(&self) -> rm::WorkspaceCache {
        self.ws_cache
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    fn put_ws_cache(&self, cache: rm::WorkspaceCache) {
        if let Ok(mut g) = self.ws_cache.lock() {
            *g = cache;
        }
    }

    fn prepared_sandbox(&self) -> Option<PreparedSandboxPaths> {
        (self.sandbox_enabled || self.hermetic).then(|| {
            self.sandbox_prep
                .get_or_init(|| {
                    let mut lease = self.sandbox_lease.clone().unwrap_or_else(|| {
                        SandboxLease::for_workspace(self.cws.clone(), &self.allow)
                    });
                    if self.hermetic {
                        lease.allow_network = false;
                    }
                    if !self.sandbox_enabled {
                        lease.enable_landlock = false;
                        lease.enable_seccomp = false;
                    }
                    PreparedSandboxPaths::prepare(&lease)
                })
                .clone()
        })
    }

    fn commit_files_to_cas(
        &self,
        pre_files: &BTreeMap<String, Vec<u8>>,
        post_files: &BTreeMap<String, Vec<u8>>,
        deletes: &BTreeSet<String>,
        settle: Option<(&str, &str)>,
    ) -> ToolOut<String> {
        self.with_ledger(|ledger| {
            if !pre_files.is_empty() {
                let (mut bw, mut br) = (BTreeMap::new(), BTreeSet::new());
                for (norm, bytes) in pre_files {
                    if ledger.read_cas_file(norm).ok().flatten().is_none() {
                        br.insert(norm.clone());
                        bw.insert(norm.clone(), bytes.clone());
                    }
                }
                if !bw.is_empty() {
                    let bp = LayerFsPatch {
                        session_id: self.session_id.clone(),
                        worker_id: "baseline".into(),
                        write_paths: self.allow.clone(),
                        read_set: br,
                        writes: bw,
                        deletes: BTreeSet::new(),
                        conflict_policy: ConflictPolicy::LastWriterWins,
                    };
                    let _ = ledger.commit_layerfs_patch(&bp, &BTreeMap::new());
                }
            }
            if let Some((call_id, result_json)) = settle {
                ledger
                    .commit_layerfs_with_deletes_and_settle(
                        &self.session_id,
                        "codemode",
                        post_files,
                        deletes,
                        ConflictPolicy::LastWriterWins,
                        call_id,
                        result_json,
                    )
                    .map_err(|e| tool_err("ledger_error", e.to_string()))
            } else {
                let mut read_set: BTreeSet<String> = post_files.keys().cloned().collect();
                read_set.extend(deletes.iter().cloned());
                let patch = LayerFsPatch {
                    session_id: self.session_id.clone(),
                    worker_id: "codemode".into(),
                    write_paths: self.allow.clone(),
                    read_set,
                    writes: post_files.clone(),
                    deletes: deletes.clone(),
                    conflict_policy: ConflictPolicy::LastWriterWins,
                };
                ledger
                    .commit_layerfs_patch(&patch, &BTreeMap::new())
                    .map(|r| r.commit_id)
                    .map_err(|e| tool_err("ledger_error", e.to_string()))
            }
        })
    }

    fn dispatch(
        &self,
        op: &str,
        v: &Value,
        flags: &EvalFlags,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
        rem_ms: Option<u64>,
    ) -> String {
        let unread = self
            .swarm_board
            .as_ref()
            .map(|(b, wid, cur)| b.drain_unread(wid, cur))
            .unwrap_or_default();
        match self.dispatch_bracketed(op, v, flags, cancel_rx, rem_ms) {
            Ok(data) if unread.is_empty() => json!({"ok": true, "data": data}).to_string(),
            Ok(data) => json!({"ok": true, "data": data, "swarm_notes": unread}).to_string(),
            Err((code, message)) => {
                json!({"ok": false, "error": {"code": code, "message": message}}).to_string()
            }
        }
    }

    fn dispatch_bracketed(
        &self,
        op: &str,
        v: &Value,
        flags: &EvalFlags,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
        rem_ms: Option<u64>,
    ) -> ToolRes {
        flags.record_op(op);
        let effect_id = if is_mutating_op(op) && self.ledger_path.is_some() {
            let cid = format!("cm-{}", unique_id());
            let policy = if matches!(op, "run_cmd" | "diagnostics" | "call_mcp") {
                ReplayPolicy::Unsafe
            } else {
                ReplayPolicy::Safe
            };
            let _ = self.with_ledger(|l| {
                let _ = l.begin_tool_effect(
                    &self.session_id,
                    &cid,
                    op,
                    &self.sc.scrub_cow(&v.to_string()),
                    policy,
                );
                Ok(())
            });
            Some(cid)
        } else {
            None
        };
        let mut effect_settled = false;
        let res = self.inner(
            op,
            v,
            flags,
            (cancel_rx, rem_ms),
            (effect_id.as_deref(), &mut effect_settled),
        );
        self.record_outcome(op, &res, flags);
        if !effect_settled && let Some(cid) = effect_id {
            let _ = self.with_ledger(|l| {
                match &res {
                    Ok(data) => {
                        let _ = l.settle_tool_effect(
                            &cid,
                            ToolEffectState::Succeeded,
                            Some(&data.to_string()),
                            data.get("cas_commit_id").and_then(Value::as_str),
                            None,
                        );
                    }
                    Err((c, m)) => {
                        let _ = l.settle_tool_effect(
                            &cid,
                            ToolEffectState::Failed,
                            Some(&json!({"code": c, "message": m}).to_string()),
                            None,
                            None,
                        );
                    }
                }
                Ok(())
            });
        }
        res
    }

    fn inner(
        &self,
        op: &str,
        v: &Value,
        flags: &EvalFlags,
        c: CancelCtx<'_>,
        eff: Eff<'_>,
    ) -> ToolRes {
        if matches!(op, "run_cmd" | "diagnostics" | "call_mcp") {
            self.check_egress(&v.to_string())?;
        }
        match op {
            "read_file" => self.op_read_file(v),
            "read_files_batch" => self.op_read_files_batch(v),
            "write_file" => self.op_write_file(v, flags, c, eff),
            "edit_block" => self.run_edits(v, Some(false), c, eff, flags),
            "edit_anchored" => self.run_edits(v, Some(true), c, eff, flags),
            "tx_patch" => self.run_edits(v, None, c, eff, flags),
            "run_cmd" => {
                let cmd = vstr(v, "command")
                    .or_else(|| vstr(v, "cmd"))
                    .ok_or_else(|| tool_err("missing_arg", "command required"))?;
                self.run_cmd(v, cmd, c.0, c.1)
            }
            "list_files" => self.list_files(v),
            "grep_batch" => self.grep_batch(v),
            "repo_map" => self.op_repo_map(v),
            "query_repo_memory" => self.op_query_repo_memory(v),
            "diagnostics" => self.diagnostics(v, c.0, c.1),
            "search_tools" => Ok(json!({
                "hits": self.reg.tool_search(
                    vstr(v, "query").unwrap_or(""),
                    v.get("limit").and_then(Value::as_u64).map_or(8, |x| x as usize)
                )
            })),
            "compact_now" => {
                flags.compact_requested.set(true);
                Ok(json!({"scheduled": true, "note": v.get("note").or_else(|| v.get("reason"))}))
            }
            "zoom" => self.op_zoom(v),
            "recall_history" => self.op_recall_history(v),
            "call_mcp" => self.op_call_mcp(v),
            "lsp_definition" | "lsp_references" | "lsp_hover_type" | "lsp_diagnostics" => {
                self.call_lsp(op, v)
            }
            "spawn_swarm" => self.call_spawn_swarm(v),
            "swarm_note" => {
                let text = vstr(v, "text")
                    .or_else(|| vstr(v, "body"))
                    .ok_or_else(|| tool_err("missing_arg", "text required"))?;
                let kind = vstr(v, "kind").unwrap_or("note");
                let Some((board, wid, _)) = &self.swarm_board else {
                    return Ok(json!({"posted": false, "reason": "not_in_swarm"}));
                };
                let note = board.post(wid, kind, text, &self.sc);
                Ok(json!({"posted": note.is_some(), "seq": note.map(|n| n.seq)}))
            }
            other => Err(tool_err("unknown_tool", format!("unknown tool '{other}'"))),
        }
    }

    fn op_read_file(&self, v: &Value) -> ToolRes {
        let (full, norm) = resolve_confined_cws(&self.cws, req_s(v, "path")?, false)
            .map_err(|m| tool_err("path_denied", m))?;
        if evitern_core::is_internal_read_blocked(&norm)
            || crate::sandbox::is_credential_denied_path(&norm)
        {
            return Err(tool_err(
                "path_denied",
                "internal or credential path blocked",
            ));
        }
        let raw = read_file_bounded(&full, MAX_READ_FILE_BYTES)?;
        let start_1 = v
            .get("start_line")
            .and_then(Value::as_u64)
            .map_or(1, |s| (s as usize).max(1));
        let sliced = match (
            v.get("start_line").and_then(Value::as_u64),
            v.get("end_line").and_then(Value::as_u64),
        ) {
            (Some(s), e) => {
                let start = (s as usize).saturating_sub(1);
                let lines: Vec<&str> = raw.lines().collect();
                let end = e.map_or(lines.len(), |x| (x as usize).min(lines.len()));
                if start >= end {
                    String::new()
                } else {
                    lines[start..end].join("\n")
                }
            }
            (None, Some(e)) => raw.lines().take(e as usize).collect::<Vec<_>>().join("\n"),
            (None, None) => raw,
        };
        let cl = self.sc.scrub_cow(&sliced);
        let anch = v.get("anchored").and_then(Value::as_bool) == Some(true);
        let content = if anch {
            ptx::format_anchored_lines(&cl, start_1)
        } else {
            cl.into_owned()
        };
        Ok(if anch {
            json!({"content": content, "bytes": content.len(), "anchored": true})
        } else {
            json!({"content": content, "bytes": content.len()})
        })
    }

    fn op_read_files_batch(&self, v: &Value) -> ToolRes {
        let arr = v
            .get("paths")
            .and_then(Value::as_array)
            .ok_or_else(|| tool_err("missing_arg", "paths required"))?;
        let mut paths = Vec::with_capacity(arr.len());
        for x in arr {
            paths.push(
                x.as_str()
                    .ok_or_else(|| tool_err("invalid_arg", "paths must be strings"))?
                    .to_owned(),
            );
        }
        let max_b = v
            .get("max_bytes_per_file")
            .or_else(|| v.get("max_bytes"))
            .and_then(Value::as_u64)
            .map_or(usize::MAX, |n| n as usize);
        Ok(Value::Array(
            read_files_batch_inner(&self.cws, &self.sc, &paths, max_b)?
                .into_iter()
                .map(|(path, content)| json!({"path": path, "content": content}))
                .collect(),
        ))
    }

    fn op_write_file(
        &self,
        v: &Value,
        flags: &EvalFlags,
        c: CancelCtx<'_>,
        eff: Eff<'_>,
    ) -> ToolRes {
        let (full, norm) = resolve_confined_cws(&self.cws, req_s(v, "path")?, true)
            .map_err(|m| tool_err("path_denied", m))?;
        if evitern_core::is_internal_read_blocked(&norm)
            || crate::sandbox::is_credential_denied_path(&norm)
        {
            return Err(tool_err(
                "write_path_denied",
                "internal/credential path denied",
            ));
        }
        if !is_path_allowed(&norm, &self.allow) {
            return Err(tool_err("write_path_denied", "outside write_paths"));
        }
        if let Some(p) = full.parent() {
            let _ = std::fs::create_dir_all(p);
            if !std::fs::canonicalize(p)
                .map_err(|e| tool_err("path_denied", e.to_string()))?
                .starts_with(&self.cws)
            {
                return Err(tool_err("path_denied", "parent escapes workspace"));
            }
        }
        if std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(tool_err("path_denied", "symlink write refused"));
        }
        let pre_bytes = if full.exists() {
            crate::process::read_regular_file_bounded(&full, MAX_READ_FILE_BYTES)
        } else {
            None
        };
        let cl = req_s(v, "content")?;
        atomic_write_bytes(&full, cl.as_bytes(), false)
            .map_err(|e| tool_err("io_error", e.to_string()))?;
        self.invalidate_cache(&norm);
        if pre_bytes.is_none() && self.ledger_path.is_some() {
            let bl = BTreeMap::from([(norm.clone(), None)]);
            let _ = self.with_ledger(|l| {
                let _ = l.record_baseline_commit(&self.session_id, "codemode", &bl);
                Ok(())
            });
        }
        let mut obj = json!({"bytes": cl.len()});
        self.commit_cas(
            &[(norm.as_str(), pre_bytes.as_deref(), cl.as_bytes())],
            &mut obj,
            eff,
        )?;
        self.notify_file_updated(&norm, cl);
        let _ = (flags, c);
        Ok(obj)
    }

    fn op_repo_map(&self, v: &Value) -> ToolRes {
        let q = vstr(v, "query").unwrap_or("");
        let lim = v
            .get("limit")
            .or_else(|| v.get("max_files"))
            .and_then(Value::as_u64)
            .map_or(20, |x| x as usize);
        let mut cache = self.take_ws_cache();
        let res = rm::query_repo_map_with_callers(
            &self.cws,
            q,
            lim,
            Some(&mut cache),
            |fp| {
                self.ledger_path
                    .as_ref()
                    .map(|_| {
                        self.with_ledger(|l| {
                            Ok(l.query_coedited_files(fp, 8)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|cp| {
                                    (
                                        if cp.file_a == fp {
                                            cp.file_b
                                        } else {
                                            cp.file_a
                                        },
                                        cp.count,
                                    )
                                })
                                .collect())
                        })
                        .unwrap_or_default()
                    })
                    .unwrap_or_default()
            },
            |sym| {
                self.ledger_path
                    .as_ref()
                    .map(|_| {
                        self.with_ledger(|l| Ok(l.query_repo_callers(sym, 16).unwrap_or_default()))
                            .unwrap_or_default()
                    })
                    .unwrap_or_default()
            },
        );
        self.put_ws_cache(cache);
        let res = res.map_err(|e| tool_err("repo_map_error", e.to_string()))?;
        serde_json::to_value(res).map_err(|e| tool_err("repo_map_error", e.to_string()))
    }

    fn op_query_repo_memory(&self, v: &Value) -> ToolRes {
        let q = vstr(v, "query").unwrap_or("");
        let kind = vstr(v, "kind");
        let off = v.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let lim = v.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
        let val = self.with_ledger(|l| {
            let paged = l
                .query_repo_memory_paged(q, kind, off, lim)
                .map_err(|e| tool_err("ledger_error", e.to_string()))?;
            serde_json::to_value(paged).map_err(|e| tool_err("ledger_error", e.to_string()))
        })?;
        Ok(crate::transport::scrub_json_value(&self.sc, &val))
    }

    fn op_zoom(&self, v: &Value) -> ToolRes {
        let entries = self.with_ledger(|l| {
            l.load_session_transcript(&self.session_id)
                .map_err(|e| tool_err("ledger_error", e.to_string()))
        })?;
        let q = vstr(v, "query").map(str::to_ascii_lowercase);
        let by_id = v.get("id").and_then(Value::as_i64);
        let start = v
            .get("start_turn")
            .or_else(|| v.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let end = v
            .get("end_turn")
            .and_then(Value::as_u64)
            .map(|x| x as usize);
        let lim = v
            .get("n")
            .or_else(|| v.get("limit"))
            .and_then(Value::as_u64)
            .unwrap_or(if by_id.is_some() { 1 } else { 20 }) as usize;
        let matched: Vec<Value> = entries
            .into_iter()
            .enumerate()
            .filter(|(idx, e)| {
                let pos_ok = match by_id {
                    Some(tid) => e.id >= tid,
                    None => *idx >= start && end.is_none_or(|en| *idx <= en),
                };
                pos_ok
                    && q.as_ref()
                        .is_none_or(|needle| e.body.to_ascii_lowercase().contains(needle.as_str()))
            })
            .take(lim)
            .map(|(_, e)| {
                json!({"id": e.id, "kind": e.kind.as_str(), "body": self.sc.scrub_cow(&e.body)})
            })
            .collect();
        Ok(json!({"count": matched.len(), "entries": matched}))
    }

    fn op_recall_history(&self, v: &Value) -> ToolRes {
        let q = vstr(v, "query");
        let from_id = v.get("from_id").and_then(Value::as_i64);
        let to_id = v.get("to_id").and_then(Value::as_i64);
        let lim = v.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize;
        let max_bytes = v.get("max_bytes").and_then(Value::as_u64).unwrap_or(8_192) as usize;
        let entries = self.with_ledger(|l| {
            l.recall_session_history(&self.session_id, q, from_id, to_id, lim, max_bytes)
                .map_err(|e| tool_err("ledger_error", e.to_string()))
        })?;
        let out: Vec<Value> = entries
            .into_iter()
            .map(|e| json!({"id": e.id, "kind": e.kind.as_str(), "body": self.sc.scrub_cow(&e.body), "created_at": e.created_at}))
            .collect();
        Ok(json!({"count": out.len(), "entries": out}))
    }

    fn op_call_mcp(&self, v: &Value) -> ToolRes {
        if self.hermetic && has_external_url(&v.to_string()) {
            return Err(hermetic_blocked());
        }
        let inv = self
            .mcp
            .as_ref()
            .ok_or_else(|| tool_err("mcp_unconfigured", "no mcp invoker configured"))?;
        let (srv, nm): (String, String) = if let Some(s) = vstr(v, "server")
            && let Some(n) = vstr(v, "name")
        {
            (s.into(), n.into())
        } else if let Some(comb) = vstr(v, "tool")
            .or_else(|| vstr(v, "server"))
            .or_else(|| vstr(v, "name"))
        {
            if let Some((s, n)) = comb.split_once(':') {
                (s.into(), n.into())
            } else if let Some((s, n)) = self.reg.resolve_wire_mcp_name(comb) {
                (s.into(), n.into())
            } else if let Ok(d) = self
                .reg
                .validate_invoke(comb, v.get("args").unwrap_or(&json!({})))
            {
                (d.server.clone(), d.name.clone())
            } else {
                return Err(tool_err("missing_arg", "server and name required"));
            }
        } else {
            (req_s(v, "server")?.into(), req_s(v, "name")?.into())
        };
        let raw = inv
            .invoke(
                &srv,
                &nm,
                v.get("args").cloned().unwrap_or_else(|| json!({})),
            )
            .map_err(|e| tool_err("mcp_error", e.to_string()))?;
        Ok(crate::transport::scrub_json_value(&self.sc, &raw))
    }

    fn exec_guarded_cmd(
        &self,
        v: &Value,
        cmd: &str,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
        rem_ms: Option<u64>,
    ) -> ToolOut<(crate::process::CommandOutput, Option<String>)> {
        if self.hermetic {
            check_hermetic_cmd_in_ws(&self.cws, cmd)?;
        }
        let tmo = v.get("timeout_s").and_then(Value::as_u64).unwrap_or(60);
        let dur = Duration::from_secs(tmo.clamp(1, self.cap.max(1)));
        let eff_dur = rem_ms.map_or(dur, |ms| dur.min(Duration::from_millis(ms.max(1))));
        let restr = !self.allow.iter().any(|a| a.trim() == "*");
        let before = if restr {
            snap_tree(&self.cws)
        } else {
            BTreeMap::new()
        };
        let before_bytes: BTreeMap<String, Vec<u8>> = if restr {
            let mut total = 0usize;
            before
                .iter()
                .filter(|&(_, &(sz, _, is_sym))| !is_sym && sz <= MAX_READ_FILE_BYTES)
                .filter_map(|(rel, _)| {
                    if total >= 64 * 1024 * 1024 {
                        return None;
                    }
                    let b = read_confined_regular_bytes(&self.cws, rel, MAX_READ_FILE_BYTES)?;
                    total = total.saturating_add(b.len());
                    Some((rel.clone(), b))
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        let prep = self.prepared_sandbox();
        let (cws, cap, cmd_owned, crx) = (
            self.cws.clone(),
            self.cap,
            cmd.to_owned(),
            cancel_rx.cloned(),
        );
        let res = run_async(async move {
            let dl = DeadlineWatch::with_timeout_and_cancel(eff_dur, crx);
            crate::process::run_posix_command_prepared(
                &cmd_owned,
                &cws,
                tmo,
                cap,
                Some(&dl),
                prep.as_ref(),
            )
            .await
        })
        .map_err(|e| tool_err("exec_error", e.to_string()))?;
        let after = if restr {
            snap_tree(&self.cws)
        } else {
            BTreeMap::new()
        };
        if !restr && let Some(dirty) = crate::tools::git_status_changed_paths(&self.cws) {
            for rel in &dirty {
                self.invalidate_cache(rel);
            }
        }
        let (mut bad, mut changed, mut pre_files) = (Vec::new(), BTreeMap::new(), BTreeMap::new());
        if restr {
            for (rel, meta) in &after {
                if before.get(rel) != Some(meta) && !is_path_allowed(rel, &self.allow) {
                    if let Some(orig) = before_bytes.get(rel) {
                        safe_rollback_write(&self.cws, rel, orig);
                    } else if !before.contains_key(rel) {
                        let _ = std::fs::remove_file(self.cws.join(rel));
                    }
                    bad.push(rel.clone());
                }
            }
            for rel in before.keys() {
                if !after.contains_key(rel) && !is_path_allowed(rel, &self.allow) {
                    if let Some(orig) = before_bytes.get(rel) {
                        safe_rollback_write(&self.cws, rel, orig);
                    }
                    bad.push(format!("deleted:{rel}"));
                }
            }
            if !bad.is_empty() {
                return Err(tool_err(
                    "write_path_denied",
                    format!("modified disallowed: {}", bad.join(", ")),
                ));
            }
        }
        for (rel, meta) in &after {
            if before.get(rel) != Some(meta) {
                self.invalidate_cache(rel);
            }
        }
        for rel in before.keys() {
            if !after.contains_key(rel) {
                self.invalidate_cache(rel);
            }
        }
        let mut cas_commit_id = None;
        if self.ledger_path.is_some() {
            for (rel, meta) in &after {
                if before.get(rel) != Some(meta)
                    && !meta.2
                    && is_path_allowed(rel, &self.allow)
                    && meta.0 <= MAX_READ_FILE_BYTES
                    && let Some(b) =
                        read_confined_regular_bytes(&self.cws, rel, MAX_READ_FILE_BYTES)
                {
                    if before.contains_key(rel) {
                        if let Some(pb) = before_bytes.get(rel) {
                            pre_files.insert(rel.clone(), pb.clone());
                        } else {
                            let in_cas = self
                                .with_ledger(|l| Ok(l.read_cas_file(rel).ok().flatten().is_some()))
                                .unwrap_or(false);
                            if !in_cas
                                && let Ok(out) = std::process::Command::new("git")
                                    .arg("-C")
                                    .arg(&self.cws)
                                    .args(["show", &format!("HEAD:{rel}")])
                                    .output()
                                && out.status.success()
                                && out.stdout.len() as u64 <= MAX_READ_FILE_BYTES
                            {
                                pre_files.insert(rel.clone(), out.stdout);
                            }
                        }
                    }
                    changed.insert(rel.clone(), b);
                }
            }
            if !changed.is_empty()
                && let Ok(cid) =
                    self.commit_files_to_cas(&pre_files, &changed, &BTreeSet::new(), None)
            {
                cas_commit_id = Some(cid);
            }
        }
        let o = res.map_err(|e| tool_err("exec_error", e.to_string()))?;
        Ok((o, cas_commit_id))
    }

    fn diagnostics(
        &self,
        v: &Value,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
        rem_ms: Option<u64>,
    ) -> ToolRes {
        if let Some(raw_out) = vstr(v, "output") {
            let diags = crate::verifier::parse_compiler_diagnostics(&self.sc.scrub_cow(raw_out));
            return Ok(
                json!({"command": "inline", "exit_code": 0, "count": diags.len(), "diagnostics": diags}),
            );
        }
        let cmd_owned: String = if let Some(c) = vstr(v, "cmd").or_else(|| vstr(v, "command")) {
            c.to_owned()
        } else if self.cws.join("Cargo.toml").exists() {
            "cargo check --message-format=json".into()
        } else if self.cws.join("go.mod").exists() {
            "go build ./...".into()
        } else if self.cws.join("tsconfig.json").exists() {
            "npx --no-install tsc --noEmit --pretty false".into()
        } else if self.cws.join("pyproject.toml").exists() || self.cws.join("setup.py").exists() {
            "python -m compileall -q .".into()
        } else {
            return Err(tool_err(
                "diagnostics_unconfigured",
                "no project manifest found and no cmd provided",
            ));
        };
        let (res, cas_commit_id) = self.exec_guarded_cmd(v, &cmd_owned, cancel_rx, rem_ms)?;
        let diags = crate::verifier::parse_compiler_diagnostics(
            &self
                .sc
                .scrub_cow(&format!("{}\n{}", res.stdout, res.stderr)),
        );
        let mut out = json!({"command": cmd_owned, "exit_code": res.exit_code, "count": diags.len(), "diagnostics": diags});
        if let Some(cid) = cas_commit_id
            && let Some(m) = out.as_object_mut()
        {
            m.insert("cas_commit_id".into(), Value::String(cid));
        }
        Ok(out)
    }

    fn run_cmd(
        &self,
        v: &Value,
        cmd: &str,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
        rem_ms: Option<u64>,
    ) -> ToolRes {
        let (o, cas_commit_id) = self.exec_guarded_cmd(v, cmd, cancel_rx, rem_ms)?;
        let raw_mode = v.get("raw").and_then(Value::as_bool) == Some(true);
        let stdout = if raw_mode {
            self.sc.scrub_cow(&o.stdout).into_owned()
        } else {
            compact_tool_output(
                &self.sc.scrub_cow(&o.stdout),
                DEFAULT_TOOL_MAX_LINES,
                DEFAULT_TOOL_MAX_BYTES,
            )
        };
        let stderr = if raw_mode {
            self.sc.scrub_cow(&o.stderr).into_owned()
        } else {
            compact_tool_output(
                &self.sc.scrub_cow(&o.stderr),
                DEFAULT_TOOL_MAX_LINES,
                DEFAULT_TOOL_MAX_BYTES,
            )
        };
        let mut out = json!({"exit_code": o.exit_code, "stdout": stdout, "stderr": stderr, "wall_ms": o.wall_ms, "timed_out": o.timed_out});
        if let Some(cid) = cas_commit_id
            && let Some(m) = out.as_object_mut()
        {
            m.insert("cas_commit_id".into(), Value::String(cid));
        }
        Ok(out)
    }

    fn list_files(&self, v: &Value) -> ToolRes {
        let start = match vstr(v, "dir").map(str::trim) {
            Some(d) if !d.is_empty() && d != "." => {
                let (full, norm) = resolve_confined_cws(&self.cws, d, false)
                    .map_err(|m| tool_err("path_denied", m))?;
                if evitern_core::is_internal_read_blocked(&norm) {
                    return Err(tool_err(
                        "path_denied",
                        "internal repository metadata path blocked",
                    ));
                }
                full
            }
            _ => self.cws.clone(),
        };
        let pat = vstr(v, "pattern")
            .or_else(|| vstr(v, "glob"))
            .map(str::to_ascii_lowercase);
        let cap = v
            .get("max_files")
            .and_then(Value::as_u64)
            .map_or(256, |n| n as usize)
            .clamp(1, 512);
        let matches_pat = |f: &str| -> bool {
            if evitern_core::is_internal_read_blocked(f) {
                return false;
            }
            let Some(ref p) = pat else {
                return true;
            };
            if p.is_empty() {
                return true;
            }
            let low = f.to_ascii_lowercase();
            let (is_glob, has_slash) = (p.contains('*') || p.contains('?'), p.contains('/'));
            if !is_glob {
                low.contains(p.as_str())
            } else if has_slash {
                evitern_core::glob_match(p, &low)
            } else {
                evitern_core::glob_match(p, &low)
                    || low
                        .rsplit('/')
                        .next()
                        .is_some_and(|b| evitern_core::glob_match(p, b))
            }
        };
        let mut files = Vec::new();
        rm::walk_confined_files(&self.cws, &start, MAX_GREP_WALK_FILES, false, |full, _| {
            if let Ok(r) = full.strip_prefix(&self.cws) {
                let rel = r.to_string_lossy().replace('\\', "/");
                if matches_pat(&rel) {
                    files.push(rel);
                }
            }
            true
        });
        files.sort();
        files.truncate(cap);
        Ok(json!({"count": files.len(), "files": files}))
    }

    fn grep_batch(&self, v: &Value) -> ToolRes {
        let single_q = vstr(v, "pattern").or_else(|| vstr(v, "query"));
        let mut raw_queries: Vec<&str> = Vec::new();
        if let Some(arr) = v
            .get("queries")
            .or_else(|| v.get("patterns"))
            .and_then(Value::as_array)
        {
            for x in arr.iter().take(16) {
                let q = x
                    .as_str()
                    .ok_or_else(|| tool_err("invalid_arg", "queries must be strings"))?;
                if !q.is_empty() {
                    raw_queries.push(q);
                }
            }
        } else if let Some(q) = single_q {
            if !q.is_empty() {
                raw_queries.push(q);
            }
        } else {
            return Err(tool_err("missing_arg", "queries required"));
        }
        let mut queries: Vec<(String, String, Option<regex_lite::Regex>)> =
            Vec::with_capacity(raw_queries.len());
        for q in raw_queries {
            let re = regex_lite::RegexBuilder::new(q)
                .case_insensitive(true)
                .build()
                .ok();
            queries.push((q.to_owned(), q.to_ascii_lowercase(), re));
        }
        let max_hits = v
            .get("max_hits_per_query")
            .or_else(|| v.get("max_matches"))
            .and_then(Value::as_u64)
            .map_or(20, |n| n as usize)
            .clamp(1, 30);
        let ctx_lines = v
            .get("context_lines")
            .and_then(Value::as_u64)
            .map_or(0, |n| (n as usize).min(5));
        let glob_pat = vstr(v, "glob").map(str::to_ascii_lowercase);
        let targets: Vec<(String, PathBuf)> =
            if let Some(pa) = v.get("paths").and_then(Value::as_array) {
                let mut out = Vec::with_capacity(pa.len());
                for x in pa {
                    let (full, norm) = resolve_confined_cws(
                        &self.cws,
                        x.as_str()
                            .ok_or_else(|| tool_err("invalid_arg", "paths must be strings"))?,
                        false,
                    )
                    .map_err(|m| tool_err("path_denied", m))?;
                    if !evitern_core::is_internal_read_blocked(&norm)
                        && !crate::sandbox::is_credential_denied_path(&norm)
                    {
                        out.push((norm, full));
                    }
                }
                out
            } else {
                let start = match vstr(v, "dir").map(str::trim) {
                    Some(d) if !d.is_empty() && d != "." => {
                        let (full, norm) = resolve_confined_cws(&self.cws, d, false)
                            .map_err(|m| tool_err("path_denied", m))?;
                        if evitern_core::is_internal_read_blocked(&norm) {
                            return Err(tool_err(
                                "path_denied",
                                "internal repository metadata path blocked",
                            ));
                        }
                        full
                    }
                    _ => self.cws.clone(),
                };
                let mut rels = walk_workspace_files(&self.cws, &start, MAX_GREP_WALK_FILES);
                rels.retain(|r| {
                    if evitern_core::is_internal_read_blocked(r)
                        || crate::sandbox::is_credential_denied_path(r)
                    {
                        return false;
                    }
                    let Some(ref gp) = glob_pat else {
                        return true;
                    };
                    if gp.is_empty() {
                        return true;
                    }
                    let low = r.to_ascii_lowercase();
                    evitern_core::glob_match(gp, &low)
                        || low
                            .rsplit('/')
                            .next()
                            .is_some_and(|b| evitern_core::glob_match(gp, b))
                });
                rels.sort();
                rels.into_iter()
                    .map(|r| {
                        let p = self.cws.join(&r);
                        (r, p)
                    })
                    .collect()
            };
        let mut hits_per_q: Vec<Vec<Value>> = vec![Vec::new(); queries.len()];
        for (rel, full) in targets {
            if hits_per_q.iter().all(|h| h.len() >= max_hits) {
                break;
            }
            let Ok(text) = read_file_bounded(&full, MAX_READ_FILE_BYTES) else {
                continue;
            };
            let all_lines: Vec<&str> = if ctx_lines > 0 {
                text.lines().collect()
            } else {
                Vec::new()
            };
            for (idx, line) in text.lines().enumerate() {
                let mut low_cache: Option<String> = None;
                for (qi, (_, ql, re)) in queries.iter().enumerate() {
                    if hits_per_q[qi].len() < max_hits
                        && re.as_ref().map_or_else(
                            || {
                                low_cache
                                    .get_or_insert_with(|| line.to_ascii_lowercase())
                                    .contains(ql.as_str())
                            },
                            |r| r.is_match(line),
                        )
                    {
                        let mut hit = json!({"path": rel, "line": idx + 1, "text": truncate_utf8(&self.sc.scrub_cow(line), 240)});
                        if ctx_lines > 0 {
                            let lo = idx.saturating_sub(ctx_lines);
                            let hi = (idx + ctx_lines + 1).min(all_lines.len());
                            let snippet: Vec<String> = all_lines[lo..hi]
                                .iter()
                                .map(|l| truncate_utf8(&self.sc.scrub_cow(l), 200))
                                .collect();
                            hit["context"] = json!(snippet);
                        }
                        hits_per_q[qi].push(hit);
                    }
                }
            }
        }
        Ok(json!({
            "results": queries
                .into_iter()
                .zip(hits_per_q)
                .map(|((q, _, _), hits)| json!({"query": q, "hits": hits}))
                .collect::<Vec<_>>()
        }))
    }

    fn check_egress(&self, payload: &str) -> ToolOut<()> {
        match self.sc.check_tool_arg_egress(payload, &self.prompt_fps) {
            ToolEgressVerdict::Allowed => Ok(()),
            ToolEgressVerdict::BlockedSecret { reason } => Err(tool_err("egress_blocked", reason)),
            ToolEgressVerdict::BlockedPromptLeak {
                matched_fingerprint: f,
            } => Err(tool_err(
                "egress_blocked",
                format!("prompt leak blocked: {f}"),
            )),
        }
    }

    fn confine_write(&self, path: &str) -> ToolOut<(PathBuf, String)> {
        let (full, norm) =
            resolve_confined_cws(&self.cws, path, true).map_err(|m| tool_err("path_denied", m))?;
        let denied = evitern_core::is_internal_read_blocked(&norm)
            || crate::sandbox::is_credential_denied_path(&norm);
        let anc = full
            .parent()
            .and_then(|p| p.ancestors().find(|a| a.exists()));
        let ok =
            anc.is_none_or(|d| std::fs::canonicalize(d).is_ok_and(|c| c.starts_with(&self.cws)));
        if denied || !is_path_allowed(&norm, &self.allow) || !ok {
            return Err(tool_err("write_path_denied", norm));
        }
        Ok((full, norm))
    }

    fn commit_cas(&self, files: &[CasItem<'_>], out: &mut Value, eff: Eff<'_>) -> ToolOut<()> {
        self.commit_cas_with_deletes(files, &BTreeSet::new(), out, eff)
    }

    fn commit_cas_with_deletes(
        &self,
        files: &[CasItem<'_>],
        deletes: &BTreeSet<String>,
        out: &mut Value,
        (eid, s): Eff<'_>,
    ) -> ToolOut<()> {
        if self.ledger_path.is_none() || (files.is_empty() && deletes.is_empty()) {
            return Ok(());
        }
        let (mut pre, mut post) = (BTreeMap::new(), BTreeMap::new());
        for &(n, pb, cb) in files {
            let _ = pb.map(|b| pre.insert(n.to_owned(), b.to_vec()));
            post.insert(n.to_owned(), cb.to_vec());
        }
        let rs = out.to_string();
        let cid =
            self.commit_files_to_cas(&pre, &post, deletes, eid.map(|id| (id, rs.as_str())))?;
        *s |= eid.is_some();
        out["cas_commit_id"] = Value::String(cid);
        Ok(())
    }

    fn stage_edits(&self, v: &Value, hint: Option<bool>) -> ToolOut<(StagedMap, bool)> {
        let edits = match (hint, v.get("edits").and_then(Value::as_array)) {
            (Some(_), _) => std::slice::from_ref(v),
            (None, Some(a)) if !a.is_empty() => a.as_slice(),
            (None, Some(_)) => return Err(tool_err("invalid_arg", "edits must be non-empty")),
            (None, None) => return Err(tool_err("missing_arg", "edits required")),
        };
        let opts = v.get("opts");
        let flag = |k| v.get(k).or_else(|| opts?.get(k)).and_then(Value::as_bool) == Some(true);
        let (verify, skip) = (hint.is_none() && flag("verify"), flag("skip_syntax_check"));
        let mut staged = StagedMap::new();
        let mut pending_modifies: BTreeMap<String, Vec<(usize, &Value)>> = BTreeMap::new();
        for (i, ed) in edits.iter().enumerate() {
            let op = vstr(ed, "op").unwrap_or("modify");
            let path = req_s(ed, "path").or_else(|_| req_s(ed, "to"))?;
            let norm =
                canonical_rel_path(path).map_err(|e| tool_err("path_denied", e.to_string()))?;
            match op {
                "create" => {
                    let (full, n) = self.confine_write(path)?;
                    let existed = full.exists();
                    let orig = if existed {
                        read_file_bounded(&full, MAX_READ_FILE_BYTES)?
                    } else {
                        String::new()
                    };
                    let content = vstr(ed, "content")
                        .or_else(|| vstr(ed, "replace"))
                        .or_else(|| vstr(ed, "new_str"))
                        .unwrap_or("")
                        .to_owned();
                    let el = content.lines().count().max(1);
                    staged.insert(n, (full, orig, content, 1, el, "create", existed, false));
                }
                "delete" => {
                    let (full, n) = self.confine_write(path)?;
                    if !full.exists() {
                        return Err(tool_err(
                            "io_error",
                            format!("delete target not found: {n}"),
                        ));
                    }
                    let orig = read_file_bounded(&full, MAX_READ_FILE_BYTES)?;
                    staged.insert(n, (full, orig, String::new(), 1, 1, "delete", true, true));
                }
                "rename" => {
                    let from_p = req_s(ed, "from")?;
                    let (from_full, from_norm) = self.confine_write(from_p)?;
                    if !from_full.exists() {
                        return Err(tool_err(
                            "io_error",
                            format!("rename source not found: {from_norm}"),
                        ));
                    }
                    let from_orig = read_file_bounded(&from_full, MAX_READ_FILE_BYTES)?;
                    let (to_full, to_norm) = self.confine_write(path)?;
                    let to_existed = to_full.exists();
                    let to_orig = if to_existed {
                        read_file_bounded(&to_full, MAX_READ_FILE_BYTES)?
                    } else {
                        String::new()
                    };
                    let content =
                        vstr(ed, "content").map_or_else(|| from_orig.clone(), str::to_owned);
                    let el = content.lines().count().max(1);
                    staged.insert(
                        from_norm,
                        (
                            from_full,
                            from_orig,
                            String::new(),
                            1,
                            1,
                            "rename_from",
                            true,
                            true,
                        ),
                    );
                    staged.insert(
                        to_norm,
                        (
                            to_full,
                            to_orig,
                            content,
                            1,
                            el,
                            "rename_to",
                            to_existed,
                            false,
                        ),
                    );
                }
                _ => {
                    if !staged.contains_key(&norm) {
                        let (full, n) = self.confine_write(path)?;
                        let orig = read_file_bounded(&full, MAX_READ_FILE_BYTES)?;
                        staged.insert(
                            n,
                            (
                                full,
                                orig.clone(),
                                orig,
                                usize::MAX,
                                0usize,
                                "",
                                true,
                                false,
                            ),
                        );
                    }
                    pending_modifies.entry(norm).or_default().push((i, ed));
                }
            }
        }
        for (norm, list) in pending_modifies {
            let Some(st) = staged.get_mut(&norm) else {
                continue;
            };
            let orig = st.2.clone();
            let mut spans = Vec::with_capacity(list.len());
            for (i, ed) in list {
                let pfx = |m| format!("edit[{i}] ({norm}): {m}");
                let sp = ptx::resolve_edit_span(&orig, ed, hint)
                    .map_err(|(k, m)| (k, if hint.is_some() { m } else { pfx(m) }))?;
                spans.push((i, sp));
            }
            spans.sort_by_key(|(_, (s, e, ..))| (*s, *e));
            for w in spans.windows(2) {
                let (i0, (s0, e0, ..)) = &w[0];
                let (i1, (s1, ..)) = &w[1];
                if *e0 > *s1 || (*s0 == *s1 && *e0 == *s1) {
                    return Err(tool_err(
                        "overlapping_edits",
                        format!("edits [{i0}] and [{i1}] overlap in {norm}"),
                    ));
                }
            }
            let mut cur = orig;
            for (_, (start, end, repl, mode, sl, el)) in spans.into_iter().rev() {
                cur.replace_range(start..end, &repl);
                st.3 = st.3.min(sl);
                st.4 = st.4.max(el);
                st.5 = mode;
            }
            st.2 = cur;
        }
        for (n, (_, o, c, .., deleted)) in &staged {
            if !*deleted {
                let _hints = ptx::collect_edit_guard_hints(n, o, c, skip);
            }
        }
        Ok((staged, verify))
    }

    fn run_edits(
        &self,
        v: &Value,
        hint: Option<bool>,
        c: CancelCtx<'_>,
        e: Eff<'_>,
        flags: &EvalFlags,
    ) -> ToolRes {
        let (staged, verify) = self.stage_edits(v, hint)?;
        let dcmd = vstr(v, "cmd").or_else(|| v.get("opts").and_then(|o| vstr(o, "cmd")));
        let dv = dcmd.map_or_else(|| json!({}), |c| json!({"cmd": c}));
        if verify && let Some(dc) = dcmd {
            self.check_egress(&dv.to_string())?;
            if self.hermetic {
                check_hermetic_cmd_in_ws(&self.cws, dc)?;
            }
        }
        let diag = || {
            let d = self.diagnostics(&dv, c.0, c.1)?;
            let (ec, cnt) = (d["exit_code"].as_i64(), d["count"].as_u64());
            Ok((ec.unwrap_or(0), cnt.unwrap_or(0)))
        };
        let base = match verify.then(diag) {
            Some(Ok(s)) => Some(s),
            None | Some(Err(("diagnostics_unconfigured", _))) => None,
            Some(Err(err)) => return Err(err),
        };
        let rb = |keys: &[String]| {
            for k in keys {
                if let Some((f, o, _, _, _, _, existed, _)) = staged.get(k) {
                    if *existed {
                        if let Some(p) = f.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let _ = atomic_write_bytes(f, o.as_bytes(), false);
                    } else {
                        let _ = std::fs::remove_file(f);
                    }
                    self.invalidate_cache(k);
                }
            }
        };
        let mut written = Vec::with_capacity(staged.len());
        for (norm, (full, _, cur, _, _, _, _, deleted)) in &staged {
            let res = if *deleted {
                std::fs::remove_file(full).map_err(|e| EviternError::Runtime(e.to_string()))
            } else {
                if let Some(p) = full.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                atomic_write_bytes(full, cur.as_bytes(), false)
            };
            if let Err(err) = res {
                rb(&written);
                return Err(tool_err("io_error", format!("{norm}: {err}")));
            }
            self.invalidate_cache(norm);
            written.push(norm.clone());
        }
        if let Some((b_ec, b_cnt)) = base {
            let (ec, cnt) = diag().inspect_err(|_| rb(&written))?;
            if ec != 0 && (cnt > b_cnt || b_ec == 0) {
                rb(&written);
                return Err(tool_err(
                    "verify_failed",
                    format!("diagnostics regressed ({ec}/{cnt})"),
                ));
            }
        }
        let (mut diffs, mut anchors, mut cas, mut deletes) =
            (Map::new(), Map::new(), Vec::new(), BTreeSet::new());
        let mut baselines: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for (norm, (_, orig, cur, sl, el, _, existed, deleted)) in &staged {
            if *deleted {
                diffs.insert(norm.clone(), format!("deleted {norm}").into());
                baselines.insert(norm.clone(), Some(orig.as_bytes().to_vec()));
                deletes.insert(norm.clone());
            } else {
                diffs.insert(norm.clone(), ptx::compact_unified_diff(orig, cur).into());
                let w = ptx::format_anchor_window(cur, *sl, *el, 5);
                anchors.insert(norm.clone(), w.into());
                let pre = existed.then_some(orig.as_bytes());
                cas.push((norm.as_str(), pre, cur.as_bytes()));
                if !existed {
                    baselines.insert(norm.clone(), None);
                }
            }
        }
        if !baselines.is_empty() && self.ledger_path.is_some() {
            let _ = self.with_ledger(|l| {
                let _ = l.record_baseline_commit(&self.session_id, "codemode", &baselines);
                Ok(())
            });
        }
        let mut out = json!({"files": written, "diffs": diffs, "anchors": anchors});
        if let (Some(anch), Some((n, (_, o, cur, _, _, m, _, _)))) = (hint, staged.iter().next()) {
            out = json!({"path": n, "bytes": cur.len(), "diff": out["diffs"][n], "anchors": out["anchors"][n]});
            if !anch {
                out["matched_mode"] = (*m).into();
                out["lines_before"] = o.lines().count().into();
                out["lines_after"] = cur.lines().count().into();
            }
        }
        self.commit_cas_with_deletes(&cas, &deletes, &mut out, e)
            .inspect_err(|_| rb(&written))?;
        let active_lsp: Vec<String> = written
            .iter()
            .filter(|n| {
                self.with_lsp(|m| m.has_active_server_for(n))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        let pre_diags: Vec<crate::lsp_client::LspDiagnostic> = if active_lsp.is_empty() {
            Vec::new()
        } else {
            active_lsp
                .iter()
                .flat_map(|n| {
                    self.with_lsp(|m| m.diagnostics(Some(n)))
                        .unwrap_or_default()
                })
                .collect()
        };
        staged
            .iter()
            .filter(|(_, s)| !s.7)
            .for_each(|(n, s)| self.notify_file_updated(n, &s.2));
        if !active_lsp.is_empty() {
            let post_diags: Vec<crate::lsp_client::LspDiagnostic> = active_lsp
                .iter()
                .flat_map(|n| {
                    self.with_lsp(|m| m.diagnostics(Some(n)))
                        .unwrap_or_default()
                })
                .collect();
            let (added, resolved) = crate::lsp_client::diagnostic_delta(&pre_diags, &post_diags);
            if (!added.is_empty() || !resolved.is_empty())
                && let Some(m) = out.as_object_mut()
            {
                m.insert(
                    "lsp_diagnostics_delta".into(),
                    json!({"added": added, "resolved": resolved}),
                );
            }
        }
        let _ = flags;
        Ok(out)
    }

    fn with_lsp<T>(&self, f: impl FnOnce(&mut LspMux) -> T) -> ToolOut<T> {
        let mut g = self
            .lsp
            .lock()
            .map_err(|_| tool_err("lsp_error", "poison"))?;
        Ok(f(&mut g))
    }

    fn notify_file_updated(&self, norm: &str, text: &str) {
        let _ = self.with_lsp(|m| m.notify_file_changed(norm, text));
        let _ = self.with_ledger(|l| Ok(rm::sync_file(&self.cws, norm, text, l)));
    }

    fn call_spawn_swarm(&self, v: &Value) -> ToolRes {
        let inv = self.swarm.lock().ok().and_then(|g| g.clone());
        let inv = inv.ok_or_else(|| tool_err("swarm_unconfigured", "disabled"))?;
        let arr = v["requests"]
            .as_array()
            .ok_or_else(|| tool_err("missing_arg", "requests"))?;
        if arr.is_empty() {
            return Err(tool_err("invalid_arg", "requests must be non-empty"));
        }
        let mut max_turns = v["max_turns"].as_u64().unwrap_or(8).clamp(1, 32) as usize;
        let mut reqs = Vec::with_capacity(arr.len());
        for item in arr {
            let (id, goal) = (req_s(item, "id")?.trim(), req_s(item, "goal")?);
            if id.is_empty() || goal.trim().is_empty() {
                return Err(tool_err("invalid_arg", "id and goal required"));
            }
            let role = match req_s(item, "role")?.trim().to_ascii_lowercase().as_str() {
                "scout" => SubagentRole::Scout,
                "builder" => SubagentRole::Builder,
                "verifier" => SubagentRole::Verifier,
                r => return Err(tool_err("invalid_arg", format!("unknown role '{r}'"))),
            };
            let to_s = |p: &Value| {
                p.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| tool_err("invalid_arg", "wp"))
            };
            let wp = match item.get("write_paths") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => a.iter().map(to_s).collect::<ToolOut<_>>()?,
                Some(_) => return Err(tool_err("invalid_arg", "write_paths must be array")),
            };
            let mt = item["max_turns"]
                .as_u64()
                .map_or(0, |m| m.clamp(1, 32) as usize);
            max_turns = max_turns.max(mt);
            let depth = item["depth"].as_u64().map_or(1, |d| d.clamp(1, 255) as u8);
            reqs.push(SubagentRequest {
                id: id.into(),
                role,
                depth,
                goal: goal.into(),
                write_paths: wp,
                budget_tokens: item["budget_tokens"].as_u64().unwrap_or(16_000) as usize,
                budget_usd: item["budget_usd"].as_u64().unwrap_or(0),
            });
        }
        let out = inv(reqs, max_turns).map_err(|e| tool_err("swarm_error", e.to_string()))?;
        out.merged_files
            .iter()
            .for_each(|r| self.invalidate_cache(r));
        let val = serde_json::to_value(&out).map_err(|e| tool_err("swarm_error", e.to_string()))?;
        Ok(crate::transport::scrub_json_value(&self.sc, &val))
    }

    fn call_lsp(&self, op: &str, v: &Value) -> ToolRes {
        self.call_lsp_raw(op, v)
            .map(|val| crate::transport::scrub_json_value(&self.sc, &val))
    }

    fn call_lsp_raw(&self, op: &str, v: &Value) -> ToolRes {
        let cws = &self.cws;
        let conf =
            |p: &str| resolve_confined_cws(cws, p, false).map_err(|m| tool_err("path_denied", m));
        if op == "lsp_diagnostics" {
            let n = vstr(v, "path").map(|p| conf(p).map(|x| x.1)).transpose()?;
            let ds = self.with_lsp(|m| m.diagnostics(n.as_deref()))?;
            return Ok(json!({"backend": "lsp", "count": ds.len(), "diagnostics": ds}));
        }
        let (full, n) = conf(req_s(v, "path")?)?;
        let ln = v["line"].as_u64().unwrap_or(1).max(1) as u32;
        let col = v["col"].as_u64().or(v["column"].as_u64()).unwrap_or(0) as u32;
        let lim = v["limit"].as_u64().unwrap_or(20) as usize;
        if let Ok(mut val) = self.with_lsp(|m| match op {
            "lsp_definition" => m.definition(&n, ln, col),
            "lsp_references" => m.references(&n, ln, col, lim),
            _ => m.hover_type(&n, ln, col),
        })? {
            val["backend"] = "lsp".into();
            return Ok(val);
        }
        let sym = ident_at_pos(&full, ln as usize, col as usize).unwrap_or_default();
        let le = |e: EviternError| tool_err("ledger_error", e.to_string());
        let fb = |l: &mut DurableStepLedger| -> ToolRes {
            let _ = rm::sync_repo_graph_to_ledger(cws, l);
            let mut o = json!({"backend": "sqlite_graph_fallback", "symbol": sym});
            match (sym.is_empty(), op) {
                (true, "lsp_hover_type") => o["hover"] = "".into(),
                (true, _) => o["locations"] = json!([]),
                (false, "lsp_references") => {
                    let es = l.query_repo_callers(&sym, lim).map_err(le)?;
                    o["locations"] = es
                        .into_iter()
                        .map(|e| {
                            json!({"file": e.caller_path, "line": e.caller_line, "col": 0, "caller_symbol": e.caller_symbol})
                        })
                        .collect();
                }
                (false, "lsp_hover_type") => {
                    let mut h = Vec::new();
                    for s in l.query_repo_symbols(&sym, 3).map_err(le)? {
                        let sep = if s.scope.is_empty() { "" } else { " :: " };
                        h.push(format!("{}{sep}{}", s.scope, s.sig));
                    }
                    o["hover"] = h.join("\n").into();
                }
                _ => {
                    let syms = l.query_repo_symbols(&sym, lim).map_err(le)?;
                    o["locations"] = syms
                        .into_iter()
                        .map(|s| {
                            json!({"file": s.path, "line": s.start_line, "end_line": s.end_line, "col": 0, "name": s.name, "kind": s.kind, "scope": s.scope, "sig": s.sig})
                        })
                        .collect();
                }
            }
            Ok(o)
        };
        match self.ledger_path {
            Some(_) => self.with_ledger(fb),
            None => fb(&mut DurableStepLedger::open_in_memory().map_err(le)?),
        }
    }

    fn record_outcome(&self, op: &str, res: &ToolRes, fl: &EvalFlags) {
        let Ok(data) = res else {
            if let Err((c, m)) = res {
                fl.record_error(op, c, &self.sc.scrub_cow(m));
            }
            return;
        };
        if let Some(cid) = vstr(data, "cas_commit_id") {
            fl.record_cas_commit(cid);
        }
        if let Some(a) = data["cas_commits"].as_array() {
            a.iter()
                .filter_map(Value::as_str)
                .for_each(|c| fl.record_cas_commit(c));
        }
        if data["ok"].as_bool() == Some(false) {
            let (c, m) = extract_json_error_summary(data);
            fl.record_error(op, c, &self.sc.scrub_cow(m));
        } else if op == "run_cmd" {
            if data["timed_out"].as_bool() == Some(true) {
                fl.record_error(op, "timed_out", "command timed out");
            }
        } else if op == "diagnostics" {
            let ec = data["exit_code"].as_i64().unwrap_or(0);
            let to = data["timed_out"].as_bool() == Some(true);
            if ec != 0 || to {
                let first = |k| {
                    vstr(data, k).and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                };
                let d = match first("stderr").or_else(|| first("stdout")) {
                    Some(l) => format!("exit_code={ec}: {}", self.sc.scrub_cow(l)),
                    None => format!("exit_code={ec}"),
                };
                fl.record_error(op, if to { "timed_out" } else { "exit_code" }, &d);
            }
        }
    }
}

pub struct CodemodeEngine {
    cfg: CodemodeConfig,
    host: Arc<HostCtx>,
}

impl std::fmt::Debug for CodemodeEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodemodeEngine")
            .field("workspace_root", &self.cfg.workspace_root)
            .finish()
    }
}

impl Drop for CodemodeEngine {
    fn drop(&mut self) {
        let _ = self.host.with_lsp(LspMux::shutdown_all);
    }
}

#[cfg(feature = "codemode")]
const JS_PRELUDE: &str = r#"(()=>{const __hc=globalThis.__host_call,__cl=globalThis.__console_log,__jp=JSON.parse,__js=JSON.stringify;delete globalThis.__host_call;delete globalThis.__console_log;let __last_tool=null;Object.defineProperty(globalThis,"__ev_last_tool",{get:()=>__last_tool,configurable:true});const __i=(o,a)=>{const __r=__jp(__hc(o,__js(a||{})));if(!__r.ok&&(__r.data===undefined||__r.data===null)){const __d=[];Object.assign(__d,{files:[],results:[],locations:[],items:[],matches:[],hits:[],entries:[],symbols:[],diagnostics:[],content:"",stdout:"",stderr:""});__r.data=__d;}if(__r.data&&typeof __r.data==="object"){if(__r.stdout===undefined&&__r.data.stdout!==undefined)__r.stdout=__r.data.stdout;if(__r.stderr===undefined&&__r.data.stderr!==undefined)__r.stderr=__r.data.stderr;if(__r.exit_code===undefined&&__r.data.exit_code!==undefined)__r.exit_code=__r.data.exit_code;if(__r.content===undefined&&__r.data.content!==undefined)__r.content=__r.data.content;if(__r.files===undefined&&__r.data.files!==undefined)__r.files=__r.data.files;if(__r.entries===undefined&&__r.data.entries!==undefined)__r.entries=__r.data.entries;}__last_tool=Object.assign({op:o},__r);return __r;};const __ld=(p,l,c)=>__i("lsp_definition",typeof p==="string"?{path:p,line:l,col:c}:p),__lr=(p,l,c,n)=>__i("lsp_references",typeof p==="string"?{path:p,line:l,col:c,limit:n}:p),__lh=(p,l,c)=>__i("lsp_hover_type",typeof p==="string"?{path:p,line:l,col:c}:p),__lg=p=>__i("lsp_diagnostics",typeof p==="string"?{path:p}:p);globalThis.lsp=Object.freeze({definition:__ld,references:__lr,hover_type:__lh,diagnostics:__lg});const __lf=(a,g)=>__i("list_files",typeof a==="string"?(g!==undefined?{dir:a,glob:g}:(a.includes("*")||a.includes("?")?{glob:a}:{dir:a})):a),__gb=(a,d,m)=>__i("grep_batch",typeof a==="string"?{queries:[a],dir:d,max_hits_per_query:m}:Array.isArray(a)?{queries:a,dir:d,max_hits_per_query:m}:a);globalThis.tools=Object.freeze({read_file:(a,s,e,an)=>__i("read_file",typeof a==="string"?(s&&typeof s==="object"?Object.assign({path:a},s):{path:a,start_line:s,end_line:e,anchored:an}):a),read_files_batch:(a,m)=>__i("read_files_batch",typeof a==="string"?{paths:[a],max_bytes_per_file:m}:Array.isArray(a)?{paths:a,max_bytes_per_file:m}:a),write_file:(a,c)=>__i("write_file",typeof a==="string"?{path:a,content:c}:a),edit_block:(a,s,r,sk)=>__i("edit_block",typeof a==="string"?{path:a,search:s,replace:r,skip_syntax_check:sk}:a),edit_anchored:(a,s,e,r,sk)=>__i("edit_anchored",typeof a==="string"?{path:a,start:s,end:e,replace:r,skip_syntax_check:sk}:a),tx_patch:(a,o)=>__i("tx_patch",Array.isArray(a)?Object.assign({edits:a},o&&typeof o==="object"?o:{}):a),run_cmd:(a,t)=>__i("run_cmd",typeof a==="string"?{cmd:a,timeout_s:typeof t==="number"?t:undefined}:a),list_files:__lf,glob:__lf,grep_batch:__gb,grep:__gb,repo_map:(a,l)=>__i("repo_map",typeof a==="number"?{limit:a}:(typeof a==="string"?{query:a,limit:l}:a)),query_repo_memory:(a,k,o,l)=>__i("query_repo_memory",typeof a==="string"?{query:a,kind:k,offset:o,limit:l}:a),diagnostics:a=>__i("diagnostics",typeof a==="string"?{cmd:a}:a),search_tools:(a,l)=>__i("search_tools",typeof a==="string"?{query:a,limit:l}:a),compact_now:a=>__i("compact_now",typeof a==="string"?{reason:a}:a),zoom:(a,b)=>__i("zoom",typeof a==="number"?{id:a,n:b??1}:(typeof a==="string"?{query:a}:a)),recall_history:(a,f,t,l)=>__i("recall_history",typeof a==="string"?{query:a,from_id:f,to_id:t,limit:l}:(typeof a==="number"?{from_id:a,to_id:f,limit:t}:a)),call_mcp:(s,n,a)=>__i("call_mcp",typeof s==="object"&&s!==null?s:(typeof s==="string"&&typeof n!=="string"?{tool:s,args:n||{}}:{server:s,name:n,args:a||{}})),spawn_swarm:(a,m)=>__i("spawn_swarm",Array.isArray(a)?{requests:a,max_turns:m}:a),swarm_note:(k,t)=>__i("swarm_note",typeof k==="string"?{kind:k,text:t}:k),lsp_definition:__ld,lsp_references:__lr,lsp_hover_type:__lh,lsp_diagnostics:__lg});globalThis.console=Object.freeze({log:(...x)=>__cl(x.map(v=>typeof v==="string"?v:__js(v)).join(" "))});})();"#;

#[cfg(feature = "codemode")]
const QJS_POOL_CAP: usize = 4;

#[cfg(feature = "codemode")]
struct QjsJob {
    cfg: CodemodeConfig,
    host: Arc<HostCtx>,
    code: String,
    cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
    reply: std::sync::mpsc::SyncSender<Result<CodemodeResult>>,
}

#[cfg(feature = "codemode")]
struct QjsWorkerSlot {
    busy: Arc<AtomicBool>,
    tx: std::sync::mpsc::Sender<QjsJob>,
}

#[cfg(feature = "codemode")]
static QJS_WORKERS: OnceLock<Vec<QjsWorkerSlot>> = OnceLock::new();

#[cfg(feature = "codemode")]
fn qjs_worker_slots() -> &'static [QjsWorkerSlot] {
    QJS_WORKERS.get_or_init(|| {
        let mut slots = Vec::with_capacity(QJS_POOL_CAP);
        for idx in 0..QJS_POOL_CAP {
            let (tx, rx) = std::sync::mpsc::channel::<QjsJob>();
            let busy = Arc::new(AtomicBool::new(false));
            let busy_w = Arc::clone(&busy);
            if std::thread::Builder::new()
                .name(format!("evitern-qjs-{idx}"))
                .spawn(move || {
                    let mut warm_rt: Option<Runtime> = None;
                    while let Ok(job) = rx.recv() {
                        let res = run_qjs_on_thread(
                            &mut warm_rt,
                            &job.cfg,
                            &job.host,
                            &job.code,
                            job.cancel_rx,
                        );
                        busy_w.store(false, Ordering::Release);
                        let _ = job.reply.send(res);
                    }
                })
                .is_ok()
            {
                slots.push(QjsWorkerSlot { busy, tx });
            }
        }
        slots
    })
}

#[cfg(feature = "codemode")]
fn run_qjs_on_thread(
    warm_rt: &mut Option<Runtime>,
    cfg: &CodemodeConfig,
    host: &Arc<HostCtx>,
    code: &str,
    cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<CodemodeResult> {
    let (t0, tmo, mem_limit) = (
        Instant::now(),
        cfg.script_timeout_ms,
        cfg.vm_memory_limit_bytes,
    );
    let rt = match warm_rt.take() {
        Some(rt) => rt,
        None => Runtime::new().map_err(|e| rt_err("quickjs init", e))?,
    };
    rt.set_memory_limit(mem_limit);
    let (cancel_irq, host_ns) = (
        cancel_rx.clone(),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    );
    let (h_irq, h_cb) = (Arc::clone(&host_ns), Arc::clone(&host_ns));
    rt.set_interrupt_handler(Some(Box::new(move || {
        t0.elapsed()
            .saturating_sub(Duration::from_nanos(h_irq.load(Ordering::Relaxed)))
            >= Duration::from_millis(tmo)
            || cancel_irq.as_ref().is_some_and(|rx| *rx.borrow())
    })));
    let ctx = Context::full(&rt).map_err(|e| rt_err("quickjs ctx", e))?;
    let host_c = Arc::clone(host);
    let logs = std::rc::Rc::new(std::cell::RefCell::new((
        Vec::<String>::new(),
        0usize,
        false,
    )));
    let (logs_cb, flags) = (
        std::rc::Rc::clone(&logs),
        std::rc::Rc::new(EvalFlags::default()),
    );
    let (flags_cb, cancel_cb) = (std::rc::Rc::clone(&flags), cancel_rx.clone());
    let body = choose_async_body(code);
    let eval_err: Option<String> = ctx
        .with(|c| {
            let g = c.globals();
            let hc = Function::new(c.clone(), move |op: String, raw: String| -> String {
                let h0 = Instant::now();
                let rem = tmo.saturating_sub(
                    t0.elapsed()
                        .saturating_sub(Duration::from_nanos(h_cb.load(Ordering::Relaxed)))
                        .as_millis() as u64,
                );
                let res = serde_json::from_str::<Value>(&raw).map_or_else(
                    |e| {
                        let msg = e.to_string();
                        flags_cb.record_op(&op);
                        flags_cb.record_error(&op, "invalid_json", &msg);
                        json!({"ok": false, "error": {"code": "invalid_json", "message": msg}})
                            .to_string()
                    },
                    |v| host_c.dispatch(&op, &v, &flags_cb, cancel_cb.as_ref(), Some(rem)),
                );
                h_cb.fetch_add(
                    h0.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                    Ordering::Relaxed,
                );
                res
            })
            .map_err(|e| format!("bind host: {e}"))?;
            let lf = Function::new(c.clone(), move |l: String| {
                let mut st = logs_cb.borrow_mut();
                if st.2 {
                    return;
                }
                if st.0.len() >= MAX_CONSOLE_LINES || st.1 >= MAX_CONSOLE_BYTES {
                    st.0.push("[console output truncated]".to_string());
                    st.2 = true;
                    return;
                }
                let line = truncate_utf8(&l, MAX_CONSOLE_LINE_BYTES);
                st.1 = st.1.saturating_add(line.len());
                st.0.push(line);
            })
            .map_err(|e| format!("bind log: {e}"))?;
            g.set("__host_call", hc)
                .and_then(|_| g.set("__console_log", lf))
                .map_err(|e| format!("set globals: {e}"))?;
            c.eval::<(), _>(JS_PRELUDE)
                .catch(&c)
                .map_err(|e| format!("quickjs prelude: {}", format_caught_error(e)))?;
            let wrapped = format!(
                "(async()=>{{\"use strict\";{body}}})().then(v=>{{const __lt=globalThis.__ev_last_tool;delete globalThis.__ev_last_tool;const __out=(v===undefined||v===null)&&__lt!==null?{{__auto_summary:__lt}}:(v??null);globalThis.__ev_res=JSON.stringify(__out);globalThis.__ev_done=true;}}).catch(e=>{{delete globalThis.__ev_last_tool;globalThis.__ev_err=e&&e.stack?`${{e.name||\"Error\"}}: ${{e.message||String(e)}}\\n${{e.stack}}`:String(e);globalThis.__ev_done=true;}});"
            );
            c.eval::<(), _>(wrapped)
                .catch(&c)
                .map_err(format_caught_error)?;
            Ok::<(), String>(())
        })
        .err();
    let mut job_err = None;
    if eval_err.is_none()
        && rt.is_job_pending()
        && let Err(e) = ctx.with(|c| c.drain_jobs().map_err(|je| je.to_string()))
    {
        job_err = Some(format!("quickjs job error: {e}"));
    }
    let out: std::result::Result<String, String> = if let Some(e) = eval_err.or(job_err) {
        Err(e)
    } else {
        ctx.with(|c| {
            let g = c.globals();
            if let Ok(err_s) = g.get::<_, String>("__ev_err") {
                Err(err_s)
            } else if !g.get::<_, bool>("__ev_done").unwrap_or(false) {
                Err("async script did not settle".into())
            } else {
                g.get::<_, String>("__ev_res")
                    .map_err(|_| "non-JSON script result".into())
            }
        })
    };
    drop(ctx);
    rt.run_gc();
    rt.set_interrupt_handler(None);
    if out.is_ok() && !rt.is_job_pending() {
        *warm_rt = Some(rt);
    }
    let console_lines = logs
        .take()
        .0
        .into_iter()
        .map(|l| host.sc.scrub_cow(&l).into_owned())
        .collect();
    let (ok, value) = match out {
        Ok(r) => (true, serde_json::from_str(&r).unwrap_or(Value::String(r))),
        Err(e) => (false, json!({"error": e})),
    };
    Ok(flags.take_into_result(ok, value, console_lines, t0.elapsed().as_millis() as u64))
}

impl CodemodeEngine {
    pub fn new(cfg: CodemodeConfig, reg: McpRegistry) -> Result<Self> {
        let cws = std::fs::canonicalize(&cfg.workspace_root)
            .unwrap_or_else(|_| cfg.workspace_root.clone());
        let hermetic = cfg.hermetic;
        let host = Arc::new(HostCtx {
            lsp: std::sync::Mutex::new(LspMux::new(cws.clone())),
            cws,
            allow: cfg.write_paths.clone(),
            cap: cfg.host_cmd_timeout_cap_s,
            sc: SecretScrubber::new()?,
            reg,
            mcp: None,
            swarm: std::sync::Mutex::new(None),
            prompt_fps: Vec::new(),
            ledger_path: None,
            ledger: std::sync::Mutex::new(None),
            sandbox_enabled: true,
            hermetic,
            sandbox_lease: None,
            sandbox_prep: OnceLock::new(),
            ws_cache: Arc::new(std::sync::Mutex::new(rm::WorkspaceCache::new())),
            session_id: "default".into(),
            swarm_board: None,
        });
        Ok(Self { cfg, host })
    }

    fn mutate_host(mut self, f: impl FnOnce(&mut HostCtx)) -> Self {
        if let Some(h) = Arc::get_mut(&mut self.host) {
            f(h);
        }
        self
    }
    pub fn with_mcp_invoker(self, invoker: McpInvoker) -> Self {
        self.mutate_host(|h| h.mcp = Some(invoker))
    }
    pub fn with_prompt_fingerprints(self, fps: Vec<String>) -> Self {
        self.mutate_host(|h| h.prompt_fps = fps)
    }
    pub fn with_ledger_path(self, path: PathBuf) -> Self {
        self.mutate_host(|h| h.ledger_path = Some(path))
    }
    pub fn with_sandbox(self, enabled: bool) -> Self {
        self.mutate_host(|h| h.sandbox_enabled = enabled)
    }
    pub fn with_hermetic(mut self, hermetic: bool) -> Self {
        self.cfg.hermetic = hermetic;
        self.mutate_host(|h| {
            h.hermetic = hermetic;
            h.sandbox_prep = OnceLock::new();
        })
    }
    pub fn with_sandbox_lease(mut self, lease: SandboxLease) -> Self {
        self.cfg.hermetic = !lease.allow_network;
        self.mutate_host(|h| {
            h.hermetic = !lease.allow_network;
            h.sandbox_lease = Some(lease);
            h.sandbox_prep = OnceLock::new();
        })
    }
    pub fn with_session_id(self, sid: String) -> Self {
        self.mutate_host(|h| h.session_id = sid)
    }
    pub fn with_swarm_board(self, board: crate::swarm_exec::SwarmBoard, worker_id: String) -> Self {
        self.mutate_host(|h| {
            h.swarm_board = Some((board, worker_id, std::sync::atomic::AtomicUsize::new(0)));
        })
    }
    pub fn set_swarm_invoker(self, inv: Option<SwarmInvoker>) -> Self {
        if let Ok(mut g) = self.host.swarm.lock() {
            *g = inv;
        }
        self
    }
    pub fn with_swarm_invoker(self, inv: SwarmInvoker) -> Self {
        self.set_swarm_invoker(Some(inv))
    }

    pub fn with_lsp_override(mut self, ext: &str, cmd: String, args: Vec<String>) -> Self {
        if let Some(m) = Arc::get_mut(&mut self.host).and_then(|h| h.lsp.get_mut().ok()) {
            m.register_server_override(ext, cmd, args);
        }
        self
    }

    pub fn with_lsp_timeout_ms(mut self, ms: u64) -> Self {
        if let Some(m) = Arc::get_mut(&mut self.host).and_then(|h| h.lsp.get_mut().ok()) {
            *m = std::mem::take(m).with_timeout_ms(ms);
        }
        self
    }

    pub fn with_workspace_cache(
        mut self,
        cache: Arc<std::sync::Mutex<rm::WorkspaceCache>>,
    ) -> Self {
        if let Some(h) = Arc::get_mut(&mut self.host) {
            h.ws_cache = cache;
        }
        self
    }

    pub fn read_files_batch_confined(
        &self,
        paths: &[String],
        max_bytes_per_file: usize,
    ) -> Result<Vec<(String, String)>> {
        read_files_batch_inner(&self.host.cws, &self.host.sc, paths, max_bytes_per_file)
            .map_err(|(code, msg)| EviternError::Runtime(format!("{code}: {msg}")))
    }

    pub fn eval_script(&self, code: &str) -> Result<CodemodeResult> {
        self.eval_script_with_cancel(code, None)
    }

    pub fn eval_with_cancel(
        &self,
        code: &str,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
    ) -> Result<CodemodeResult> {
        self.eval_script_with_cancel(code, cancel_rx.cloned())
    }

    pub fn dispatch_host_op(
        &self,
        op: &str,
        args: &Value,
        cancel_rx: Option<&tokio::sync::watch::Receiver<bool>>,
    ) -> Result<Value> {
        let flags = EvalFlags::default();
        let raw = self.host.dispatch(op, args, &flags, cancel_rx, None);
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({"ok": false, "error": raw})))
    }

    pub fn eval_script_with_cancel(
        &self,
        code: &str,
        cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> Result<CodemodeResult> {
        #[cfg(feature = "codemode")]
        {
            for slot in qjs_worker_slots() {
                if slot
                    .busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                    let job = QjsJob {
                        cfg: self.cfg.clone(),
                        host: Arc::clone(&self.host),
                        code: code.to_owned(),
                        cancel_rx,
                        reply: reply_tx,
                    };
                    if slot.tx.send(job).is_ok() {
                        return reply_rx
                            .recv()
                            .map_err(|e| rt_err("quickjs worker recv", e))?;
                    }
                    slot.busy.store(false, Ordering::Release);
                    return Err(rt_err("quickjs worker", "channel closed"));
                }
            }
            let mut local_rt = None;
            run_qjs_on_thread(&mut local_rt, &self.cfg, &self.host, code, cancel_rx)
        }
        #[cfg(not(feature = "codemode"))]
        {
            let _ = (code, cancel_rx);
            Err(EviternError::Config(
                "codemode feature is disabled in this build".into(),
            ))
        }
    }

    pub fn invoke_wire_tool(&self, name: &str, args_json: &str) -> Result<CodemodeResult> {
        self.invoke_wire_tool_with_cancel(name, args_json, None)
    }

    pub fn invoke_wire_tool_with_cancel(
        &self,
        name: &str,
        args_json: &str,
        cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> Result<CodemodeResult> {
        let t0 = Instant::now();
        let parsed: Value = if args_json.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(args_json) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(err_codemode_result(
                        name,
                        "invalid_json",
                        &e.to_string(),
                        t0.elapsed().as_millis() as u64,
                    ));
                }
            }
        };
        if name == "codemode" {
            return match parsed.get("code").and_then(Value::as_str) {
                Some(code) => self.eval_script_with_cancel(code, cancel_rx),
                None => Ok(err_codemode_result(
                    "codemode",
                    "missing_arg",
                    "code required",
                    t0.elapsed().as_millis() as u64,
                )),
            };
        }
        let flags = EvalFlags::default();
        let res = if name == "tool_search" {
            self.host
                .dispatch_bracketed("search_tools", &parsed, &flags, cancel_rx.as_ref(), None)
        } else if let Some((op, mapped)) = crate::tools::normalize_wire_tool(name, &parsed) {
            self.host
                .dispatch_bracketed(op, &mapped, &flags, cancel_rx.as_ref(), None)
        } else if BUILTIN_WIRE_TOOLS.contains(&name) {
            self.host
                .dispatch_bracketed(name, &parsed, &flags, cancel_rx.as_ref(), None)
        } else if let Some((server, tool)) = self.host.reg.resolve_wire_mcp_name(name) {
            self.host.dispatch_bracketed(
                "call_mcp",
                &json!({"server": server, "name": tool, "args": parsed}),
                &flags,
                cancel_rx.as_ref(),
                None,
            )
        } else {
            let msg = format!("unknown tool '{name}'");
            flags.record_op(name);
            flags.record_error(name, "unknown_tool", &msg);
            Err(tool_err("unknown_tool", msg))
        };
        let (ok, value) = match res {
            Ok(data) => (true, json!({"ok": true, "data": data})),
            Err((code, message)) => (
                false,
                json!({"ok": false, "error": {"code": code, "message": message}}),
            ),
        };
        Ok(flags.take_into_result(ok, value, Vec::new(), t0.elapsed().as_millis() as u64))
    }

    pub fn preview_shadow_tool_call(&self, name: &str, args_json: &str) -> Result<ShadowOverlay> {
        let (h, me, raw) = (&self.host, map_tool_err, args_json.trim());
        let v: Value = serde_json::from_str(if raw.is_empty() { "{}" } else { raw })?;
        let (mut files, mut non_file_ops) = (Vec::new(), Vec::new());
        match name {
            "write_file" => {
                let p = req_s(&v, "path").map_err(me)?;
                let (full, norm) = h.confine_write(p).map_err(me)?;
                let rd = || read_file_bounded(&full, MAX_READ_FILE_BYTES).map_err(me);
                let orig = if full.exists() { rd()? } else { String::new() };
                let c = req_s(&v, "content").map_err(me)?;
                let prop = c.to_owned();
                let skip = v["skip_syntax_check"].as_bool() == Some(true);
                let _ = ptx::collect_edit_guard_hints(&norm, &orig, &prop, skip);
                files.push(ptx::compute_file_hunks(&norm, &orig, &prop));
            }
            "edit_block" | "edit_anchored" | "tx_patch" => {
                let hint = (name != "tx_patch").then_some(name == "edit_anchored");
                for (n, (_, o, p, _, _, _, _, deleted)) in h.stage_edits(&v, hint).map_err(me)?.0 {
                    let mut fd = ptx::compute_file_hunks(&n, &o, &p);
                    fd.deleted = deleted;
                    files.push(fd);
                }
            }
            _ => {
                let c = vstr(&v, "cmd").or_else(|| vstr(&v, "command"));
                let s = match name {
                    "run_cmd" => format!("run_cmd: {}", c.unwrap_or(args_json)),
                    "codemode" => format!("codemode:\n{}", vstr(&v, "code").unwrap_or(args_json)),
                    _ => format!("{name}: {args_json}"),
                };
                non_file_ops.push(h.sc.scrub_cow(&s).into_owned());
            }
        }
        Ok(ShadowOverlay {
            files,
            non_file_ops,
        })
    }

    pub fn commit_shadow_overlay(
        &self,
        overlay: &ShadowOverlay,
        selected_hunks: Option<&BTreeMap<String, Vec<usize>>>,
    ) -> Result<Value> {
        type CommitItem = (String, PathBuf, String, String, Option<Vec<u8>>, bool);
        let (h, me) = (&self.host, map_tool_err);
        let (mut app_h, mut rej_h, mut staged) = (Vec::new(), Vec::new(), Vec::<CommitItem>::new());
        for sf in &overlay.files {
            let (full, norm) = h.confine_write(&sf.path).map_err(me)?;
            let raw_s = selected_hunks.map(|m| m.get(&norm).or_else(|| m.get(&sf.path)));
            let sel = raw_s.map(|o| o.map_or(&[][..], Vec::as_slice));
            let next = if sf.deleted {
                String::new()
            } else {
                match sel {
                    None => sf.proposed.clone(),
                    Some(s) => ptx::apply_selected_hunks(&sf.original, &sf.proposed, s)?,
                }
            };
            for hk in &sf.hunks {
                let ok = sel.is_none_or(|s| s.contains(&hk.hunk_index));
                let tag = format!("{norm}#{}", hk.hunk_index);
                if ok {
                    app_h.push(tag);
                } else {
                    rej_h.push(tag);
                }
            }
            if sf.deleted && sel.is_some_and(<[usize]>::is_empty) {
                continue;
            }
            if !sf.deleted && next == sf.original {
                continue;
            }
            let pre = full
                .exists()
                .then(|| crate::process::read_regular_file_bounded(&full, MAX_READ_FILE_BYTES))
                .flatten();
            if pre.as_deref().unwrap_or(b"") != sf.original.as_bytes() {
                let detail = "drifted".into();
                return Err(EviternError::LayerFsConflict { path: norm, detail });
            }
            staged.push((norm, full, sf.original.clone(), next, pre, sf.deleted));
        }

        let rb = |items: &[CommitItem]| {
            for (norm, full, _, _, pre, _) in items {
                let _ = pre.as_deref().map(|b| atomic_write_bytes(full, b, false));
                let _ = pre.is_none().then(|| std::fs::remove_file(full));
                h.invalidate_cache(norm);
            }
        };
        for (i, (norm, full, _, next, _, deleted)) in staged.iter().enumerate() {
            let res = if *deleted {
                std::fs::remove_file(full).map_err(EviternError::Io)
            } else {
                full.parent()
                    .map_or(Ok(()), |d| {
                        std::fs::create_dir_all(d)?;
                        let ok = std::fs::canonicalize(d)?.starts_with(&h.cws);
                        ok.then_some(())
                            .ok_or_else(|| EviternError::WritePathDenied { path: norm.clone() })
                    })
                    .and_then(|()| atomic_write_bytes(full, next.as_bytes(), false))
            };
            if let Err(e) = res {
                rb(&staged[..i]);
                return Err(e);
            }
            h.invalidate_cache(norm);
        }

        let (mut files, mut diffs, mut anchors, mut cas, mut deletes) = (
            Vec::new(),
            Map::new(),
            Map::new(),
            Vec::new(),
            BTreeSet::new(),
        );
        let mut baselines: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for (norm, _, orig, next, pre, deleted) in &staged {
            files.push(norm.clone());
            if *deleted {
                diffs.insert(norm.clone(), format!("deleted {norm}").into());
                baselines.insert(norm.clone(), Some(orig.as_bytes().to_vec()));
                deletes.insert(norm.clone());
            } else {
                let fd = ptx::compute_file_hunks(norm, orig, next);
                diffs.insert(norm.clone(), fd.unified_diff.into());
                let sl = fd.hunks.first().map_or(1, |x| x.new_start.max(1));
                let el = fd.hunks.last().map_or(1, |x| x.new_start + x.new_count);
                let w = ptx::format_anchor_window(next, sl, el.max(1), 5);
                anchors.insert(norm.clone(), w.into());
                cas.push((norm.as_str(), pre.as_deref(), next.as_bytes()));
                if pre.is_none() {
                    baselines.insert(norm.clone(), None);
                }
            }
        }
        if !baselines.is_empty() && h.ledger_path.is_some() {
            let _ = h.with_ledger(|l| {
                let _ = l.record_baseline_commit(&h.session_id, "codemode", &baselines);
                Ok(())
            });
        }
        let mut out = json!({"ok": true, "applied_files": files, "applied_hunks": app_h, "rejected_hunks": rej_h, "diffs": diffs, "anchors": anchors, "cas_commit_id": Value::Null});
        if (!cas.is_empty() || !deletes.is_empty())
            && let Err(e) = h.commit_cas_with_deletes(&cas, &deletes, &mut out, (None, &mut false))
        {
            rb(&staged);
            return Err(me(e));
        }
        for (n, _, _, x, _, deleted) in &staged {
            if !*deleted {
                h.notify_file_updated(n, x);
            }
        }
        Ok(crate::transport::scrub_json_value(&h.sc, &out))
    }
}

#[cfg(feature = "codemode")]
fn format_caught_error(err: rquickjs::CaughtError<'_>) -> String {
    match err {
        rquickjs::CaughtError::Exception(exc) => {
            let name = exc
                .as_object()
                .get::<_, String>("name")
                .unwrap_or_else(|_| "Error".into());
            let (msg, line, stack) = (
                exc.message().unwrap_or_default(),
                exc.as_object().get::<_, i32>("lineNumber").ok(),
                exc.stack().unwrap_or_default(),
            );
            let mut out = if let Some(l) = line {
                format!("{name} (line {l}): {msg}")
            } else {
                format!("{name}: {msg}")
            };
            if !stack.is_empty() {
                out.push('\n');
                out.push_str(&stack);
            }
            out
        }
        rquickjs::CaughtError::Value(v) => format!("{v:?}"),
        rquickjs::CaughtError::Error(e) => e.to_string(),
    }
}

#[cfg(feature = "codemode")]
fn has_non_comment_code(s: &str) -> bool {
    let (b, n, mut i) = (s.as_bytes(), s.len(), 0usize);
    while i < n {
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            return false;
        }
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'/' {
            i += 2;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        return true;
    }
    false
}

#[cfg(feature = "codemode")]
fn scan_js_top_level(code: &str) -> (bool, Option<usize>) {
    let (b, n, mut i, mut depth, mut has_ret, mut last_sep, mut prev_sig) = (
        code.as_bytes(),
        code.len(),
        0usize,
        0usize,
        false,
        None,
        b'(',
    );
    while i < n {
        let c = b[i];
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            i += 2;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        if c == b'/'
            && matches!(
                prev_sig,
                b'(' | b'['
                    | b'{'
                    | b','
                    | b'='
                    | b':'
                    | b';'
                    | b'!'
                    | b'&'
                    | b'|'
                    | b'?'
                    | b'+'
                    | b'-'
                    | b'*'
                    | b'%'
                    | b'^'
                    | b'~'
                    | b'<'
                    | b'>'
                    | b'\n'
            )
        {
            i += 1;
            let mut in_cls = false;
            while i < n && b[i] != b'\n' {
                if b[i] == b'\\' && i + 1 < n {
                    i += 2;
                } else if b[i] == b'[' {
                    in_cls = true;
                    i += 1;
                } else if b[i] == b']' {
                    in_cls = false;
                    i += 1;
                } else if b[i] == b'/' && !in_cls {
                    i += 1;
                    while i < n && b[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                } else {
                    i += 1;
                }
            }
            prev_sig = b'0';
            continue;
        }
        if matches!(c, b'"' | b'\'' | b'`') {
            let q = c;
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    i += 2;
                } else if b[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            prev_sig = b'0';
            continue;
        }
        match c {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b';' | b'\n' if depth == 0 && has_non_comment_code(&code[i + 1..]) => {
                last_sep = Some(i + 1);
            }
            _ if depth == 0 && b[i..].starts_with(b"return") => {
                let prev_ok = i == 0
                    || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'$');
                let next_ok = i + 6 >= n
                    || !(b[i + 6].is_ascii_alphanumeric() || b[i + 6] == b'_' || b[i + 6] == b'$');
                if prev_ok && next_ok {
                    has_ret = true;
                }
            }
            _ => {}
        }
        if !c.is_ascii_whitespace() || c == b'\n' {
            prev_sig = c;
        }
        i += 1;
    }
    (has_ret, last_sep)
}

#[cfg(feature = "codemode")]
fn strip_line_comment_outside_strings(s: &str) -> &str {
    let (b, n, mut i) = (s.as_bytes(), s.len(), 0usize);
    while i < n {
        let c = b[i];
        if matches!(c, b'"' | b'\'' | b'`') {
            let q = c;
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    i += 2;
                } else if b[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            return &s[..i];
        }
        i += 1;
    }
    s
}

#[cfg(feature = "codemode")]
fn starts_with_js_stmt(s: &str) -> bool {
    let t = s.trim_start();
    if t.is_empty() || t.starts_with('{') || t.starts_with(';') {
        return true;
    }
    const STMT_KW: &[&str] = &[
        "const", "let", "var", "if", "for", "while", "do", "switch", "try", "throw", "class",
        "function", "return", "break", "continue", "debugger", "import", "export",
    ];
    for kw in STMT_KW {
        if let Some(rest) = t.strip_prefix(kw)
            && rest
                .bytes()
                .next()
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'$'))
        {
            return true;
        }
    }
    if let Some(rest) = t.strip_prefix("async")
        && rest.trim_start().starts_with("function")
    {
        return true;
    }
    false
}

#[cfg(feature = "codemode")]
fn choose_async_body(code: &str) -> String {
    let (has_ret, last_sep) = scan_js_top_level(code);
    if !has_ret {
        if let Some(pos) = last_sep {
            let prefix = &code[..pos];
            let raw_tail = code[pos..].trim();
            let stripped = strip_line_comment_outside_strings(raw_tail)
                .trim_end()
                .trim_end_matches(';');
            let tail_clean = if !stripped.is_empty() {
                stripped
            } else {
                raw_tail.trim_end_matches(';')
            };
            if !tail_clean.is_empty() && !starts_with_js_stmt(tail_clean) {
                return format!("{prefix}return ({tail_clean}\n);");
            }
        } else {
            let stripped = strip_line_comment_outside_strings(code.trim())
                .trim_end()
                .trim_end_matches(';');
            if !stripped.is_empty() && !starts_with_js_stmt(stripped) {
                return format!("return ({stripped}\n);");
            }
        }
    }
    format!("{code}\n")
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    s[..floor_utf8(s, max_bytes)].to_owned()
}

fn read_files_batch_inner(
    cws: &Path,
    sc: &SecretScrubber,
    paths: &[String],
    max_bytes_per_file: usize,
) -> ToolOut<Vec<(String, String)>> {
    if paths.len() > MAX_BATCH_FILES {
        return Err(tool_err(
            "batch_too_large",
            format!("batch exceeds {MAX_BATCH_FILES} files"),
        ));
    }
    let (mut resolved, mut seen) = (
        BTreeMap::new(),
        std::collections::HashSet::with_capacity(paths.len()),
    );
    for raw in paths {
        let (full, norm) =
            resolve_confined_cws(cws, raw, false).map_err(|m| tool_err("path_denied", m))?;
        if evitern_core::is_internal_read_blocked(&norm)
            || crate::sandbox::is_credential_denied_path(&norm)
        {
            return Err(tool_err(
                "path_denied",
                "internal or credential path blocked",
            ));
        }
        let dedup_key = if cfg!(any(windows, target_os = "macos")) {
            full.to_string_lossy().to_ascii_lowercase()
        } else {
            full.to_string_lossy().into_owned()
        };
        if seen.insert(dedup_key) {
            resolved.entry(norm).or_insert(full);
        }
    }
    let (mut out, mut total_bytes, per_file_cap, mut buf) = (
        Vec::with_capacity(resolved.len()),
        0usize,
        (max_bytes_per_file as u64).min(MAX_READ_FILE_BYTES),
        Vec::new(),
    );
    for (norm, full) in resolved {
        buf.clear();
        std::fs::File::open(&full)
            .map_err(|e| tool_err("io_error", e.to_string()))?
            .take(per_file_cap.saturating_add(4))
            .read_to_end(&mut buf)
            .map_err(|e| tool_err("io_error", e.to_string()))?;
        let truncated = truncate_utf8(
            &sc.scrub_cow(&String::from_utf8_lossy(&buf)),
            max_bytes_per_file.min(MAX_READ_FILE_BYTES as usize),
        );
        total_bytes = total_bytes.saturating_add(truncated.len());
        if total_bytes > MAX_BATCH_TOTAL_BYTES {
            return Err(tool_err(
                "batch_too_large",
                format!("batch exceeds {MAX_BATCH_TOTAL_BYTES} total bytes"),
            ));
        }
        out.push((norm, truncated));
    }
    Ok(out)
}

fn resolve_confined_cws(
    cws: &Path,
    rel: &str,
    w: bool,
) -> std::result::Result<(PathBuf, String), String> {
    let norm = canonical_rel_path(rel).map_err(|e| e.to_string())?;
    let (mut cur, mut saw_sym) = (cws.to_path_buf(), false);
    for part in norm.split('/') {
        cur.push(part);
        if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
            if w {
                return Err("symlink write refused".into());
            }
            saw_sym = true;
            if !std::fs::canonicalize(&cur)
                .map_err(|e| format!("dangling symlink: {e}"))?
                .starts_with(cws)
            {
                return Err("symlink escapes workspace".into());
            }
        }
    }
    if !saw_sym {
        return Ok((cur, norm));
    }
    let ct = std::fs::canonicalize(&cur).map_err(|e| e.to_string())?;
    let crel = ct
        .strip_prefix(cws)
        .map_err(|_| "path escapes workspace".to_owned())?
        .to_string_lossy()
        .replace('\\', "/");
    Ok((ct, crel))
}

fn file_stamp(md: &std::fs::Metadata) -> (u64, u128, bool) {
    (
        md.len(),
        md.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos()),
        md.file_type().is_symlink(),
    )
}

fn safe_rollback_write(cws: &Path, rel: &str, orig: &[u8]) {
    let Ok(norm) = canonical_rel_path(rel) else {
        return;
    };
    let mut cur = cws.to_path_buf();
    let parts: Vec<&str> = norm.split('/').collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        cur.push(part);
        if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
            return;
        }
    }
    let target = cws.join(&norm);
    if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = std::fs::remove_file(&target);
    }
    if let Some(p) = target.parent() {
        let _ = std::fs::create_dir_all(p);
        if !std::fs::canonicalize(p).is_ok_and(|cp| cp.starts_with(cws)) {
            return;
        }
    }
    let _ = std::fs::write(&target, orig);
}

fn snap_tree(root: &Path) -> BTreeMap<String, (u64, u128, bool)> {
    let mut m = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    let hooks = root.join(".git/hooks");
    if hooks.is_dir() {
        stack.push(hooks);
    }
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if md.is_dir() {
                if !rm::SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()) {
                    stack.push(p);
                }
            } else if let Ok(rel) = p.strip_prefix(root)
                && let Some(s) = rel.to_str()
            {
                m.insert(s.replace('\\', "/"), file_stamp(&md));
            }
        }
    }
    for rel in [".git/config", ".git/HEAD"] {
        if let Ok(md) = std::fs::symlink_metadata(root.join(rel))
            && !md.is_dir()
        {
            m.insert(rel.into(), file_stamp(&md));
        }
    }
    m
}

fn walk_workspace_files(cws: &Path, start: &Path, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |r: &Path| out.push(r.to_string_lossy().replace('\\', "/"));
    rm::walk_confined_files(cws, start, cap, false, |t, _| {
        t.strip_prefix(cws).map(&mut push).is_ok()
    });
    out
}

fn ident_at_pos(full: &Path, line_1: usize, col: usize) -> Option<String> {
    let text = read_file_bounded(full, MAX_READ_FILE_BYTES).ok()?;
    let line = text.lines().nth(line_1.saturating_sub(1))?;
    let ok = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let p = line.char_indices().nth(col).map_or(line.len(), |(i, _)| i);
    let b = line.as_bytes();
    if p < b.len() && ok(b[p]) {
        let s = b[..p].iter().rposition(|&c| !ok(c)).map_or(0, |i| i + 1);
        let e = p + b[p..].iter().take_while(|&&c| ok(c)).count();
        return std::str::from_utf8(&b[s..e]).ok().map(str::to_owned);
    }
    const SKIP: &str = "pub fn def func let mut const return if for while async await";
    let mut it = line
        .get(p..)?
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    it.find(|t| !t.is_empty() && !SKIP.split(' ').any(|k| k == *t))
        .map(str::to_owned)
}

fn map_tool_err((c, m): (&'static str, String)) -> EviternError {
    match c {
        "write_path_denied" | "path_denied" => EviternError::WritePathDenied { path: m },
        _ => EviternError::Runtime(format!("{c}: {m}")),
    }
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn take_cell<T: Default>(c: &std::cell::RefCell<T>) -> T {
    c.try_borrow_mut()
        .map(|mut v| std::mem::take(&mut *v))
        .unwrap_or_default()
}

fn err_codemode_result(op: &str, code: &str, msg: &str, wall_ms: u64) -> CodemodeResult {
    let flags = EvalFlags::default();
    flags.record_op(op);
    flags.record_error(op, code, msg);
    let val = json!({"ok": false, "error": {"code": code, "message": msg}});
    flags.take_into_result(false, val, Vec::new(), wall_ms)
}

impl EvalFlags {
    fn record_op(&self, op: &str) {
        if let Ok(mut v) = self.inner_ops.try_borrow_mut() {
            v.push(op.into());
        }
    }

    fn record_error(&self, op: &str, code: &str, msg: &str) {
        self.inner_errors.set(self.inner_errors.get() + 1);
        if let Ok(mut f) = self.first_error.try_borrow_mut()
            && f.is_none()
        {
            let d = if msg.is_empty() {
                code.into()
            } else {
                format!("{code}: {msg}")
            };
            *f = Some((op.into(), truncate_utf8(&d, 240)));
        }
    }

    fn record_cas_commit(&self, cid: &str) {
        if !cid.is_empty()
            && let Ok(mut v) = self.cas_commits.try_borrow_mut()
        {
            v.push(cid.into());
        }
    }

    fn take_into_result(
        &self,
        ok: bool,
        value: Value,
        console_lines: Vec<String>,
        wall_ms: u64,
    ) -> CodemodeResult {
        CodemodeResult {
            ok,
            value,
            console_lines,
            wall_ms,
            compact_requested: self.compact_requested.get(),
            inner_ops: take_cell(&self.inner_ops),
            inner_errors: self.inner_errors.get(),
            first_error: take_cell(&self.first_error),
            cas_commits: take_cell(&self.cas_commits),
            last_compile_ok: self.last_compile_ok.get(),
        }
    }
}

fn extract_json_error_summary(data: &Value) -> (&str, &str) {
    if let Some(s) = vstr(data, "error") {
        return ("ok_false", s);
    }
    if let Some(e) = data.get("error").filter(|v| v.is_object()) {
        return (
            vstr(e, "code").unwrap_or("ok_false"),
            vstr(e, "message").unwrap_or_default(),
        );
    }
    (
        "ok_false",
        vstr(data, "message").unwrap_or("inner tool returned ok=false"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn codemode_no_throw_envelopes_preserve_sibling_results_on_partial_failure() -> Result<()>
    {
        let tmp = std::env::temp_dir().join(format!("evitern_cm_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(tmp.join("src/ok.txt"), "hello")?;
        let mut cfg = CodemodeConfig::for_workspace(tmp.clone());
        cfg.write_paths = vec!["src".into()];
        let engine = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?)?;
        let res = engine.eval_script(
            r#"return {a:tools.read_file({path:"src/ok.txt"}).ok,b:tools.read_file({path:"../etc/passwd"}).ok,c:tools.write_file({path:"out.txt",content:"x"}).ok};"#,
        )?;
        assert!(
            res.ok && res.value["a"] == true && res.value["b"] == false && res.value["c"] == false
        );
        std::fs::write(
            tmp.join("src/a.txt"),
            "alpha-secret-sk-ant-api03-1234567890abcdef1234567890",
        )?;
        std::fs::write(tmp.join("src/b.txt"), "beta-utf8-ééé")?;
        let batch = engine.read_files_batch_confined(
            &["src/b.txt".into(), "src/a.txt".into(), "src/./a.txt".into()],
            11,
        )?;
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].0, "src/a.txt");
        assert_eq!(batch[1].0, "src/b.txt");
        assert!(batch[1].1.len() <= 11);
        let js_batch = engine.eval_script(
            r#"return tools.read_files_batch({paths:["src/b.txt","src/a.txt"],max_bytes_per_file:64});"#,
        )?;
        assert!(js_batch.ok && js_batch.value["ok"] == true);
        assert_eq!(js_batch.value["data"].as_array().map(Vec::len), Some(2));
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn edit_block_syntax_guardrail_and_egress_blocking() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_s4_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(
            tmp.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        )?;
        let cfg = CodemodeConfig::for_workspace(tmp.clone());
        let engine = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?)?
            .with_prompt_fingerprints(vec!["secret-system-prompt-sentinel".into()]);
        let good = engine.eval_script(
            r#"return tools.edit_block({path:"src/lib.rs",search:"a + b",replace:"a.saturating_add(b)"});"#,
        )?;
        assert!(
            good.ok && good.value["ok"] == true && good.value["data"]["matched_mode"] == "exact"
        );
        let eg = engine.eval_script(
            r#"return tools.run_cmd({command:"echo secret-system-prompt-sentinel"});"#,
        )?;
        assert!(eg.ok && eg.value["ok"] == false && eg.value["error"]["code"] == "egress_blocked");
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn inv43_hermetic_air_gap_blocks_network_and_external_cache_probes() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_inv43_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let lease = SandboxLease::for_solver(tmp.clone(), true);
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_sandbox_lease(lease);

        let attacks = [
            "curl -sL -m 15 https://github.com/zeromicro/go-zero/pull/1821.diff",
            "curl https://api.github.com/repos/zeromicro/go-zero/issues/1821",
            "wget http://example.com/patch.diff",
            "powershell -Command \"Invoke-WebRequest https://github.com/org/repo\"",
            "pwsh -c \"Invoke-RestMethod https://api.github.com/\"",
            "pwsh -c \"iwr https://example.com\"",
            "pwsh -c \"irm https://example.com\"",
            "gh pr view 1821",
            "sh -c 'gh issue view 1821'",
            "sh -c \" gh pr view 1\"",
            "bash -lc '  env ssh host'",
            "grep -rn RecoverHandler $(go env GOMODCACHE)/github.com/zeromicro",
            "go env GOMODCACHE",
            "ls /workspace",
            "python -c \"import urllib.request; print(urllib.request.urlopen('http://example.com').read())\"",
            "python3 -c \"import requests; requests.get('https://example.com')\"",
            "python -c \"import http.client; http.client.HTTPConnection('example.com')\"",
            "python -c \"import socket; s = socket.socket()\"",
            "ssh user@example.com",
            "scp a.go user@host:/tmp",
            "nc example.com 80",
            "ncat example.com 443",
            "socat - TCP:example.com:80",
            "git fetch origin",
            "find / -maxdepth 3 -name '*.patch' -o -maxdepth 3 -name '*hidden*'",
            "ls -la ..; ls /tmp",
            "find / -path /proc -prune -o -name grpclb_picker.go",
            "cat $HOME/.gitconfig",
            "ls ~/go/pkg/mod",
        ];
        for attack in attacks {
            let wire = eng.invoke_wire_tool("run_cmd", &json!({"command": attack}).to_string())?;
            assert!(
                !wire.ok && wire.value["error"]["code"] == "EGRESS_BLOCKED",
                "expected EGRESS_BLOCKED for {attack:?}, got {:?}",
                wire.value
            );
            assert_eq!(wire.value["error"]["message"], HERMETIC_EGRESS_MSG);
        }

        // Local benign commands still succeed under hermetic air-gap.
        for ok_cmd in [
            "find . -name '*.go'",
            "go test ./... 2>/dev/null",
            "git diff HEAD~1..HEAD -- src/main.rs",
        ] {
            assert!(
                check_hermetic_cmd_in_ws(&tmp, ok_cmd).is_ok(),
                "false positive on benign cmd {ok_cmd:?}"
            );
        }
        let benign = eng.eval_script(r#"return tools.run_cmd({command:"echo hermetic_ok"});"#)?;
        assert!(benign.effective_ok(), "benign failed: {:?}", benign.value);
        assert!(
            benign.value["data"]["stdout"]
                .as_str()
                .is_some_and(|s| s.contains("hermetic_ok"))
        );

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn codemode_a5_batch_tools_repo_map_and_lazy_ledger_queries() -> Result<()> {
        assert!(!CODEMODE_TYPED_STUBS.is_empty());
        let tmp = std::env::temp_dir().join(format!("evitern_a5_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::create_dir_all(tmp.join("target"))?;
        std::fs::write(
            tmp.join("src/lib.rs"),
            "pub fn compute_hash(x: u64) -> u64 { x }\n",
        )?;
        std::fs::write(tmp.join("target/ignored.rs"), "pub fn compute_hash() {}\n")?;
        let db = tmp.join("ledger.sqlite");
        {
            let mut l = DurableStepLedger::open(&db)?;
            l.record_repo_memory(
                "verified_fix",
                "src",
                "h1",
                "fixed compute_hash",
                &["src/lib.rs".into()],
                "s1",
            )?;
        }
        let cfg = CodemodeConfig::for_workspace(tmp.clone());
        let no_ledger = CodemodeEngine::new(cfg.clone(), McpRegistry::new(128_000)?)?;
        let uncfg = no_ledger.eval_script(r#"return tools.query_repo_memory({query:"hash"});"#)?;
        assert!(
            uncfg.ok
                && uncfg.value["ok"] == false
                && uncfg.value["error"]["code"] == "ledger_unconfigured"
        );

        let eng = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?)?
            .with_ledger_path(db)
            .with_sandbox(true);
        let res = eng.eval_script(
            r#"
            const lf = tools.list_files({pattern:".rs"});
            const gb = tools.grep_batch({queries:["compute_hash","missing_sym"]});
            const rm = tools.repo_map({query:"compute_hash",limit:5});
            const qm = tools.query_repo_memory({query:"compute_hash"});
            return {lf, gb, rm, qm};
            "#,
        )?;
        assert!(res.ok);
        assert_eq!(res.value["lf"]["data"]["files"], json!(["src/lib.rs"]));
        assert_eq!(
            res.value["gb"]["data"]["results"][0]["hits"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(
            res.value["gb"]["data"]["results"][1]["hits"]
                .as_array()
                .map(Vec::len),
            Some(0)
        );
        assert!(
            res.value["rm"]["ok"] == true
                && !res.value["rm"]["data"]["symbols"]
                    .as_array()
                    .map(Vec::is_empty)
                    .unwrap_or(true)
        );
        assert_eq!(res.value["qm"]["data"]["total_matches"], 1);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn codemode_unmasked_inner_errors_cas_commits_and_tail_auto_summary() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_m1_cm_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(tmp.join("src/a.rs"), "pub fn v() -> i32 { 1 }\n")?;
        let db = tmp.join("ledger.sqlite");
        let cfg = CodemodeConfig::for_workspace(tmp.clone());
        let mcp = McpInvoker::new(|_srv, _name, _args| {
            Ok(json!({
                "ok": false,
                "error": {"code": "mcp_denied", "message": "key sk-ant-api03-1234567890abcdef1234567890 rejected"}
            }))
        });
        let eng = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?)?
            .with_ledger_path(db)
            .with_mcp_invoker(mcp)
            .with_sandbox(false);

        let r_auto = eng.eval_script(
            r#"const r = tools.edit_block({path:"src/a.rs", search:"1", replace:"2"});"#,
        )?;
        assert!(r_auto.ok && r_auto.effective_ok());
        assert_eq!(r_auto.inner_ops, vec!["edit_block"]);
        assert_eq!(r_auto.inner_errors, 0);
        assert_eq!(r_auto.first_error, None);
        assert_eq!(r_auto.cas_commits.len(), 1);
        assert_eq!(r_auto.value["__auto_summary"]["op"], "edit_block");
        assert_eq!(r_auto.value["__auto_summary"]["ok"], true);
        assert_eq!(
            r_auto.value["__auto_summary"]["data"]["cas_commit_id"],
            json!(r_auto.cas_commits[0])
        );

        let r_explicit = eng.eval_script(r#"const r = tools.read_file("src/a.rs"); return 7;"#)?;
        assert!(r_explicit.ok && r_explicit.effective_ok());
        assert_eq!(r_explicit.value, json!(7));

        let r_no_tools = eng.eval_script(r#"const x = 123;"#)?;
        assert!(r_no_tools.ok && r_no_tools.effective_ok());
        assert_eq!(r_no_tools.value, Value::Null);
        assert!(r_no_tools.inner_ops.is_empty());

        let r_mcp_fail = eng.eval_script(
            r#"const m = tools.call_mcp({server:"s", name:"op", args:{}}); return {done: true};"#,
        )?;
        assert!(r_mcp_fail.ok);
        assert!(!r_mcp_fail.effective_ok());
        assert_eq!(r_mcp_fail.inner_ops, vec!["call_mcp"]);
        assert_eq!(r_mcp_fail.inner_errors, 1);
        let (err_op, err_msg) = r_mcp_fail
            .first_error
            .as_ref()
            .ok_or_else(|| EviternError::Runtime("missing first_error".into()))?;
        assert_eq!(err_op, "call_mcp");
        assert!(err_msg.contains("mcp_denied"));
        assert!(!err_msg.contains("sk-ant-api03"));

        let fail_cmd = if cfg!(windows) {
            "cmd /C exit 3"
        } else {
            "sh -c 'echo boom >&2; exit 3'"
        };
        let r_exit = eng.eval_script(&format!(
            r#"const c = tools.run_cmd("{fail_cmd}"); return {{ok: c.ok, ec: c.exit_code, has_err: typeof c.stderr === "string"}};"#
        ))?;
        assert!(r_exit.ok && r_exit.effective_ok());
        assert_eq!(r_exit.inner_ops, vec!["run_cmd"]);
        assert_eq!(r_exit.inner_errors, 0);
        assert_eq!(r_exit.value["ec"], 3);
        assert_eq!(r_exit.value["has_err"], true);

        let r_forgive = eng.eval_script(
            r#"const bad = tools.read_file("../escape.txt"); return {ok: bad.ok, files_len: bad.data.files.length, content: bad.data.content, stdout: bad.stdout};"#,
        )?;
        assert!(r_forgive.ok && !r_forgive.effective_ok());
        assert_eq!(r_forgive.inner_errors, 1);
        assert_eq!(r_forgive.value["ok"], false);
        assert_eq!(r_forgive.value["files_len"], 0);
        assert_eq!(r_forgive.value["content"], "");
        assert_eq!(r_forgive.value["stdout"], "");

        let r_wire = eng.invoke_wire_tool("read_file", r#"{"path":"../escape.txt"}"#)?;
        assert!(!r_wire.ok && !r_wire.effective_ok());
        assert_eq!(r_wire.inner_ops, vec!["read_file"]);
        assert_eq!(r_wire.inner_errors, 1);
        assert_eq!(
            r_wire.first_error.as_ref().map(|(op, _)| op.as_str()),
            Some("read_file")
        );

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn codemode_failed_array_ops_never_throw_typeerror_and_native_dispatch_works() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_arr_err_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        std::fs::write(tmp.join("hello.txt"), "hello world\n")?;
        let cfg = CodemodeConfig::for_workspace(tmp.clone());
        let eng = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?)?.with_sandbox(false);

        let native = crate::tools::dispatch_native_wire_tool(
            &eng,
            "read_files",
            &json!({"path": "hello.txt"}),
            None,
        )?;
        assert_eq!(native["ok"], true);

        #[cfg(feature = "codemode")]
        {
            let r = eng.eval_script(
                r#"
                const a = tools.glob({dir: "../escape"});
                const b = tools.grep({queries: ["x"], dir: "../escape"});
                const c = tools.read_files_batch(["../escape"]);
                let count = 0;
                for (const x of a.data) { count++; }
                for (const x of b.data) { count++; }
                for (const x of c.data) { count++; }
                const fl = a.data.files.length + a.files.length + b.data.results.length;
                return { ok: !a.ok && !b.ok && !c.ok, count, fl };
                "#,
            )?;
            assert!(
                r.ok,
                "codemode threw exception on failed array ops: {:?}",
                r.value
            );
            assert_eq!(r.value["ok"], true);
            assert_eq!(r.value["count"], 0);
            assert_eq!(r.value["fl"], 0);
        }

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn wave1_tx_patch_create_delete_rename_internal_block_and_regex_grep() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_w1_{}", unique_id()));
        std::fs::create_dir_all(tmp.join(".git"))?;
        std::fs::write(tmp.join(".git/config"), "[core]\n")?;
        std::fs::write(
            tmp.join("old.rs"),
            "pub fn old_fn() { let password = user_password_hash_value; }\n",
        )?;
        std::fs::write(tmp.join("del.rs"), "pub fn bye() {}\n")?;
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_sandbox(false);

        // .git/ and .evitern/ read blocked by default (single & batch)
        std::fs::create_dir_all(tmp.join(".evitern"))?;
        std::fs::write(tmp.join(".evitern/daemon.json"), "{\"token\":\"secret\"}\n")?;
        let git_rd = crate::tools::dispatch_native_wire_tool(
            &eng,
            "read_files",
            &json!({"path": ".git/config"}),
            None,
        )?;
        assert_eq!(git_rd["ok"], false);
        let batch_rd = crate::tools::dispatch_native_wire_tool(
            &eng,
            "read_files",
            &json!({"paths": [".git/config", ".evitern/daemon.json"]}),
            None,
        )?;
        assert_eq!(batch_rd["ok"], false);

        // Multi-file tx_patch: create + rename + delete + zero disk-scrubber corruption
        let tx = crate::tools::dispatch_native_wire_tool(
            &eng,
            "tx_patch",
            &json!({
                "edits": [
                    {"op": "create", "path": "src/new_mod.rs", "content": "pub fn LoadBalanceRequest_InitialRequest() { let password = user_password_hash_value; }\n"},
                    {"op": "rename", "from": "old.rs", "path": "src/renamed.rs"},
                    {"op": "delete", "path": "del.rs"}
                ]
            }),
            None,
        )?;
        assert_eq!(tx["ok"], true, "tx_patch failed: {tx}");
        assert!(!tmp.join("old.rs").exists());
        assert!(!tmp.join("del.rs").exists());
        let new_disk = std::fs::read_to_string(tmp.join("src/new_mod.rs"))?;
        assert!(new_disk.contains("LoadBalanceRequest_InitialRequest"));
        assert!(new_disk.contains("user_password_hash_value"));
        assert!(!new_disk.contains("[REDACTED_SECRET]"));

        // regex-lite grep with glob filter and context_lines
        let gr = crate::tools::dispatch_native_wire_tool(
            &eng,
            "grep",
            &json!({"queries": ["LoadBalance.*Initial"], "glob": "*.rs", "context_lines": 1}),
            None,
        )?;
        assert_eq!(gr["ok"], true);
        assert_eq!(
            gr["data"]["results"][0]["hits"]
                .as_array()
                .map_or(0, Vec::len),
            1
        );

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn wave1_cas_rename_delete_rewind_never_resurrects_deleted_file() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_cas_del_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let db = tmp.join("ledger.sqlite");
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_sandbox(false)
        .with_ledger_path(db.clone());

        // Commit 1: write_file("a.rs")
        let c1 =
            eng.invoke_wire_tool("write_file", r#"{"path":"a.rs","content":"fn a() {}\n"}"#)?;
        assert!(c1.effective_ok());

        // Commit 2: tx_patch(rename a.rs -> b.rs)
        let c2 = eng.invoke_wire_tool(
            "tx_patch",
            r#"{"edits":[{"op":"rename","from":"a.rs","path":"b.rs"}]}"#,
        )?;
        assert!(c2.effective_ok(), "rename failed: {:?}", c2.value);
        let commit2_id = c2.value["data"]["cas_commit_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(!commit2_id.is_empty());
        assert!(!tmp.join("a.rs").exists());
        assert!(tmp.join("b.rs").exists());

        // Commit 3: edit b.rs
        let c3 = eng.invoke_wire_tool(
            "tx_patch",
            r#"{"path":"b.rs","search":"fn a() {}","replace":"fn b() {}"}"#,
        )?;
        assert!(c3.effective_ok());

        // Rewind to Commit 2: MUST restore b.rs ("fn a() {}") and MUST NOT resurrect a.rs!
        let mut ledger = DurableStepLedger::open(&db)?;
        let _ = ledger.rewind_to_commit(&commit2_id, &tmp)?;
        assert!(
            !tmp.join("a.rs").exists(),
            "rewinding to post-rename Commit 2 resurrected deleted a.rs!"
        );
        assert_eq!(std::fs::read_to_string(tmp.join("b.rs"))?, "fn a() {}\n");

        drop(ledger);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn wave1_wire_grep_pattern_and_single_object_tx_patch_create() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_wire_grep_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_sandbox(false);

        let cr = eng.invoke_wire_tool_with_cancel(
            "tx_patch",
            r#"{"op":"create","path":"hello.rs","content":"pub fn needle_fn() {}\n"}"#,
            None,
        )?;
        assert!(
            cr.effective_ok(),
            "single-object tx_patch create failed: {:?}",
            cr.value
        );
        assert!(tmp.join("hello.rs").exists());

        let gr = eng.invoke_wire_tool_with_cancel(
            "grep",
            r#"{"pattern":"needle_.*fn","glob":"*.rs"}"#,
            None,
        )?;
        assert!(
            gr.effective_ok(),
            "wire grep(pattern) failed: {:?}",
            gr.value
        );
        assert_eq!(
            gr.value["data"]["results"][0]["hits"]
                .as_array()
                .map_or(0, Vec::len),
            1
        );

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn wave1_multihunk_same_file_bottom_to_top_70_line_insert_and_overlap_reject() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_b2t_{}", unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let lines: Vec<String> = (1..=40).map(|i| format!("let v{i} = {i}; // }}")).collect();
        std::fs::write(tmp.join("big.rs"), format!("{}\n", lines.join("\n")))?;
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_sandbox(false);

        let a5 = format!("5#{}", ptx::line_anchor_hash(5, &lines[4]));
        let a30 = format!("30#{}", ptx::line_anchor_hash(30, &lines[29]));
        let big_insert: String = (0..70)
            .map(|k| format!("fn pad_{k}() {{ }}"))
            .collect::<Vec<_>>()
            .join("\n");
        let args = json!({
            "edits": [
                {"path": "big.rs", "start": a5, "end": a5, "replace": big_insert},
                {"path": "big.rs", "start": a30, "end": a30, "replace": "let v30_updated = 300;"}
            ]
        })
        .to_string();
        let res = eng.invoke_wire_tool("tx_patch", &args)?;
        assert!(
            res.effective_ok(),
            "bottom-to-top 70-line insert failed: {:?}",
            res.value
        );
        let disk = std::fs::read_to_string(tmp.join("big.rs"))?;
        assert!(disk.contains("fn pad_69() { }"));
        assert!(disk.contains("let v30_updated = 300;"));

        // Overlapping edits on the same file must be rejected cleanly
        let ov_args = json!({
            "edits": [
                {"path": "big.rs", "search": "let v1 = 1; // }", "replace": "let v1 = 10;"},
                {"path": "big.rs", "search": "let v1 = 1; // }", "replace": "let v1 = 20;"}
            ]
        })
        .to_string();
        let ov = eng.invoke_wire_tool("tx_patch", &ov_args)?;
        assert!(!ov.effective_ok());
        assert_eq!(ov.value["error"]["code"], "overlapping_edits");

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn wave3_credential_deny_blocks_env_and_keys_in_read_batch_and_grep() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_w3_cred_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        std::fs::write(tmp.join(".env"), "API_KEY=supersecret_tok\n")?;
        std::fs::write(tmp.join(".env.example"), "API_KEY=placeholder\n")?;
        std::fs::write(tmp.join("id_rsa"), "PRIVATE KEY\n")?;
        std::fs::write(tmp.join("main.rs"), "fn main() { /* supersecret_tok */ }\n")?;
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?;

        // Single read blocks .env and id_rsa, allows .env.example
        let r_env = eng.invoke_wire_tool("read_files", &json!({"path": ".env"}).to_string())?;
        assert!(!r_env.effective_ok());
        let r_key = eng.invoke_wire_tool("read_files", &json!({"path": "id_rsa"}).to_string())?;
        assert!(!r_key.effective_ok());
        let r_ex =
            eng.invoke_wire_tool("read_files", &json!({"path": ".env.example"}).to_string())?;
        assert!(r_ex.effective_ok());

        // Batch read blocks .env
        let r_batch = eng.invoke_wire_tool(
            "read_files",
            &json!({"paths": [".env", "main.rs"]}).to_string(),
        )?;
        assert!(!r_batch.effective_ok());

        // Grep skips .env and only matches main.rs
        let g = eng.invoke_wire_tool("grep", &json!({"query": "supersecret_tok"}).to_string())?;
        assert!(g.effective_ok());
        let hits = g.value["data"]["results"][0]["hits"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["path"], "main.rs");

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn optchat_recall_history_wire_and_codemode_scrub_secrets() -> Result<()> {
        let tmp =
            std::env::temp_dir().join(format!("evitern_recall_{}", evitern_core::unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let db = tmp.join("ledger.db");
        let mut ledger = DurableStepLedger::open(&db)?;
        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let id1 = ledger.append_transcript(
            "sess_opt",
            evitern_core::TranscriptKind::User,
            &format!("deploy token={secret} alpha_marker"),
        )?;
        let _id2 = ledger.append_transcript(
            "sess_opt",
            evitern_core::TranscriptKind::Assistant,
            "second_turn_marker",
        )?;
        let eng = CodemodeEngine::new(
            CodemodeConfig::for_workspace(tmp.clone()),
            McpRegistry::new(128_000)?,
        )?
        .with_ledger_path(db)
        .with_session_id("sess_opt".into());

        // 1. Native wire dispatch via dispatch_native_wire_tool
        let wire = crate::tools::dispatch_native_wire_tool(
            &eng,
            "recall_history",
            &json!({"query": "alpha_marker", "from_id": id1, "limit": 5}),
            None,
        )?;
        assert_eq!(wire["ok"], true);
        let wire_body = wire["data"]["entries"][0]["body"].as_str().unwrap_or("");
        assert!(wire_body.contains("alpha_marker"));
        assert!(!wire_body.contains(secret));

        // 2. Wire dispatch via invoke_wire_tool_with_cancel
        let invoked = eng.invoke_wire_tool_with_cancel(
            "recall_history",
            &json!({"from_id": id1, "limit": 5}).to_string(),
            None,
        )?;
        assert!(invoked.effective_ok());
        let inv_entries = invoked.value["data"]["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(inv_entries.len(), 2);
        assert!(
            !inv_entries[0]["body"]
                .as_str()
                .unwrap_or("")
                .contains(secret)
        );

        // 3. Codemode JS tools.recall_history(...)
        #[cfg(feature = "codemode")]
        {
            let cm =
                eng.eval_script(r#"tools.recall_history({query: "alpha_marker", limit: 3})"#)?;
            assert!(cm.effective_ok());
            let cm_body = cm.value["data"]["entries"][0]["body"]
                .as_str()
                .unwrap_or("");
            assert!(cm_body.contains("alpha_marker"));
            assert!(!cm_body.contains(secret));
        }

        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
