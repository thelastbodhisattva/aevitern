use crate::process::{DeadlineWatch, run_isolated_command};
use crate::transport::{ChatMessage, LlmRequest, LlmTransport};
use evitern_core::*;
use rquickjs::{Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::sync::Semaphore;

macro_rules! dto {
    ($(#[$m:meta])* $name:ident { $($f:ident: $t:ty),* $(,)? }) => {
        #[derive(Debug, Clone)] $(#[$m])*
        pub struct $name { $(pub $f: $t),* }
    };
}
dto!(CodemodeConfig { workspace_root: PathBuf, write_paths: Vec<String>, host_cmd_timeout_cap_s: u64, vm_memory_limit_bytes: usize, script_timeout_ms: u64 });
impl CodemodeConfig {
    pub fn for_workspace(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            write_paths: vec!["*".into()],
            host_cmd_timeout_cap_s: 86_400,
            vm_memory_limit_bytes: 64 * 1024 * 1024,
            script_timeout_ms: 60_000,
        }
    }
}
dto!(#[derive(PartialEq, Serialize, Deserialize)] CodemodeResult { ok: bool, value: Value, console_lines: Vec<String>, wall_ms: u64 });

#[derive(Debug, Clone)]
pub struct System1Client {
    tr: LlmTransport,
    prov: ProviderConfig,
    role: RoleBinding,
    key: Option<String>,
    sem: Arc<Semaphore>,
}
fn rt_err(p: &str, e: impl std::fmt::Display) -> EviternError {
    EviternError::Runtime(format!("{p}: {e}"))
}
async fn acquire_permit_with_deadline<'a>(
    sem: &'a Semaphore,
    dl: Option<&DeadlineWatch>,
) -> Result<tokio::sync::SemaphorePermit<'a>> {
    if dl.is_some_and(DeadlineWatch::is_expired) {
        return Err(EviternError::DeadlineExceeded(
            "system1 semaphore deadline exceeded".into(),
        ));
    }
    match dl {
        None => sem.acquire().await.map_err(|e| rt_err("semaphore", e)),
        Some(watch) => {
            let mut rx = watch.subscribe();
            let rem = watch.remaining();
            tokio::select! {
                res = sem.acquire() => res.map_err(|e| rt_err("semaphore", e)),
                _ = tokio::time::sleep(rem) => Err(EviternError::DeadlineExceeded(
                    "system1 semaphore deadline exceeded".into(),
                )),
                _ = rx.changed() => Err(EviternError::DeadlineExceeded(
                    "system1 semaphore deadline exceeded".into(),
                )),
            }
        }
    }
}
impl System1Client {
    pub fn new(
        tr: LlmTransport,
        prov: ProviderConfig,
        role: RoleBinding,
        key: Option<String>,
        max_c: usize,
    ) -> Self {
        Self {
            tr,
            prov,
            role,
            key,
            sem: Arc::new(Semaphore::new(max_c.clamp(1, 4))),
        }
    }
    pub async fn decide(
        &self,
        state: &Value,
        qs: &Value,
        dl: Option<&DeadlineWatch>,
    ) -> Result<Value> {
        let _p = acquire_permit_with_deadline(&self.sem, dl).await?;
        let t0 = Instant::now();
        let (answers, usage) = self
            .tr
            .send_systemone(
                &self.prov,
                &self.role,
                self.key.as_deref(),
                state,
                qs,
                None,
                dl,
            )
            .await?;
        Ok(json!({"answers": answers, "usage": usage, "wall_ms": t0.elapsed().as_millis() as u64}))
    }
    pub async fn classify(
        &self,
        label: &str,
        items: &[String],
        dl: Option<&DeadlineWatch>,
    ) -> Result<Value> {
        let l = label.to_ascii_lowercase();
        if l.contains("final code verif") || l.contains("approve patch") || l.contains("stage b") {
            return Err(EviternError::ProtocolGuard(
                "System-1 classify is triage-only, never final verification".into(),
            ));
        }
        let trim: Vec<String> = items
            .iter()
            .map(|s| s.chars().take(240).collect())
            .collect();
        if self.prov.protocol == ProtocolFormat::SystemOne {
            let mut qm = serde_json::Map::new();
            if trim.is_empty() {
                qm.insert("summary".into(), json!({"type":"noul","instructions":format!("Assess '{label}' with empty items."),"criteria":{"0":"no","1":"yes"}}));
            } else {
                for (i, it) in trim.iter().enumerate() {
                    qm.insert(format!("item_{i}"), json!({"type":"choice","instructions":format!("Classify {i} for '{label}': {it}"),"criteria":{"relevant":"Actionable","ignore":"Noise"}}));
                }
            }
            return self
                .decide(
                    &json!({"label": label, "items": trim}),
                    &Value::Object(qm),
                    dl,
                )
                .await;
        }
        let body: Vec<String> = trim
            .iter()
            .enumerate()
            .map(|(i, s)| format!("[{i}] {s}"))
            .collect();
        self.call(
            "Fast System-1 triage classifier. Return JSON only.",
            format!("Triage: {label}\n{}", body.join("\n")),
            dl,
        )
        .await
    }
    pub async fn extract(
        &self,
        hint: &str,
        blob: &str,
        dl: Option<&DeadlineWatch>,
    ) -> Result<Value> {
        let t: String = blob.chars().take(16_000).collect();
        self.call(
            "Extract compact JSON root-cause clusters only.",
            format!("Schema: {hint}\n{t}"),
            dl,
        )
        .await
    }
    pub async fn distill_context(
        &self,
        g: &str,
        raw: &str,
        dl: Option<&DeadlineWatch>,
    ) -> Result<Value> {
        self.extract(&format!("distill_for:{g}"), raw, dl).await
    }
    async fn call(&self, sys: &str, user: String, dl: Option<&DeadlineWatch>) -> Result<Value> {
        let _p = acquire_permit_with_deadline(&self.sem, dl).await?;
        let msgs = vec![
            ChatMessage {
                role: "system".into(),
                content: sys.into(),
            },
            ChatMessage {
                role: "user".into(),
                content: user,
            },
        ];
        let mut req = LlmRequest::simple(msgs, 512, false);
        req.temperature = Some(0.0);
        let r = self
            .tr
            .send(&self.prov, &self.role, self.key.as_deref(), &req, dl)
            .await?;
        Ok(
            json!({"raw": r.text, "usage": r.usage, "wall_ms": (r.throughput.total_wall_s * 1_000.0) as u64}),
        )
    }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}
fn vstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn req_s<'a>(v: &'a Value, k: &str) -> std::result::Result<&'a str, (&'static str, String)> {
    vstr(v, k).ok_or(("missing_arg", format!("{k} required")))
}

const MAX_READ_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BATCH_FILES: usize = 128;
const MAX_BATCH_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONSOLE_LINES: usize = 1_024;
const MAX_CONSOLE_BYTES: usize = 1024 * 1024;
const MAX_CONSOLE_LINE_BYTES: usize = 16 * 1024;

fn read_file_bounded(
    path: &Path,
    max_bytes: u64,
) -> std::result::Result<String, (&'static str, String)> {
    let f = std::fs::File::open(path).map_err(|e| ("io_error", e.to_string()))?;
    if let Ok(md) = f.metadata()
        && md.len() > max_bytes
    {
        return Err((
            "file_too_large",
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    let mut buf = Vec::new();
    f.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ("io_error", e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err((
            "file_too_large",
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    String::from_utf8(buf).map_err(|e| ("io_error", e.to_string()))
}

struct HostCtx {
    ws: PathBuf,
    allow: Vec<String>,
    cap: u64,
    sc: SecretScrubber,
    reg: McpRegistry,
    s1: Option<System1Client>,
}
type ToolRes = std::result::Result<Value, (&'static str, String)>;
impl HostCtx {
    fn dispatch(&self, op: &str, v: &Value) -> String {
        match self.inner(op, v) {
            Ok(data) => json!({"ok": true, "data": data}).to_string(),
            Err((code, message)) => {
                json!({"ok": false, "error": {"code": code, "message": message}}).to_string()
            }
        }
    }
    fn inner(&self, op: &str, v: &Value) -> ToolRes {
        match op {
            "read_file" => {
                let (full, _) = resolve_confined(&self.ws, req_s(v, "path")?, false)
                    .map_err(|m| ("path_denied", m))?;
                let raw = read_file_bounded(&full, MAX_READ_FILE_BYTES)?;
                let cl = self.sc.scrub(&raw);
                Ok(json!({"content": cl, "bytes": cl.len()}))
            }
            "read_files_batch" => {
                let arr = v
                    .get("paths")
                    .and_then(Value::as_array)
                    .ok_or(("missing_arg", "paths required".into()))?;
                let mut paths = Vec::with_capacity(arr.len());
                for x in arr {
                    let s = x
                        .as_str()
                        .ok_or(("invalid_arg", "paths must be strings".into()))?;
                    paths.push(s.to_owned());
                }
                let max_bytes = v
                    .get("max_bytes_per_file")
                    .and_then(Value::as_u64)
                    .map_or(usize::MAX, |n| n as usize);
                let files = read_files_batch_inner(&self.ws, &self.sc, &paths, max_bytes)?;
                let items: Vec<Value> = files
                    .into_iter()
                    .map(|(path, content)| json!({"path": path, "content": content}))
                    .collect();
                Ok(Value::Array(items))
            }
            "write_file" => {
                let (full, norm) = resolve_confined(&self.ws, req_s(v, "path")?, true)
                    .map_err(|m| ("path_denied", m))?;
                if !is_path_allowed(&norm, &self.allow) {
                    return Err(("write_path_denied", "outside write_paths".into()));
                }
                let cws =
                    std::fs::canonicalize(&self.ws).map_err(|e| ("path_denied", e.to_string()))?;
                if let Some(p) = full.parent() {
                    let _ = std::fs::create_dir_all(p);
                    let cp =
                        std::fs::canonicalize(p).map_err(|e| ("path_denied", e.to_string()))?;
                    if !cp.starts_with(&cws) {
                        return Err(("path_denied", "parent escapes workspace".into()));
                    }
                }
                if let Ok(m) = std::fs::symlink_metadata(&full)
                    && m.file_type().is_symlink()
                {
                    return Err(("path_denied", "symlink write refused".into()));
                }
                let cl = self.sc.scrub(req_s(v, "content")?);
                std::fs::write(&full, &cl).map_err(|e| ("io_error", e.to_string()))?;
                Ok(json!({"bytes": cl.len()}))
            }
            "run_cmd" => self.run_cmd(v, req_s(v, "command")?),
            "search_tools" => {
                let lim = v
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(8, |x| x as usize);
                Ok(json!({"hits": self.reg.tool_search(vstr(v, "query").unwrap_or(""), lim)}))
            }
            "compact_now" => Ok(json!({"scheduled": true, "note": v.get("note")})),
            "models_classify" | "models_extract" => self.run_s1(op, v),
            other => Err(("unknown_tool", format!("unknown tool '{other}'"))),
        }
    }
    fn run_cmd(&self, v: &Value, cmd: &str) -> ToolRes {
        let tmo = v.get("timeout_s").and_then(Value::as_u64).unwrap_or(60);
        let restr = !self.allow.iter().any(|a| a.trim() == "*");
        let before = if restr {
            snap_tree(&self.ws)
        } else {
            BTreeMap::new()
        };
        let res = block_on(run_isolated_command(cmd, &self.ws, tmo, self.cap, None));
        if restr {
            let after = snap_tree(&self.ws);
            let mut bad: Vec<String> = after
                .iter()
                .filter(|&(rel, meta)| {
                    before.get(rel) != Some(meta) && !is_path_allowed(rel, &self.allow)
                })
                .map(|(rel, _)| {
                    if !before.contains_key(rel) {
                        let _ = std::fs::remove_file(self.ws.join(rel));
                    }
                    rel.clone()
                })
                .collect();
            for rel in before.keys() {
                if !after.contains_key(rel) && !is_path_allowed(rel, &self.allow) {
                    bad.push(format!("deleted:{rel}"));
                }
            }
            if !bad.is_empty() {
                return Err((
                    "write_path_denied",
                    format!("modified disallowed: {}", bad.join(", ")),
                ));
            }
        }
        let o = res.map_err(|e| ("exec_error", e.to_string()))?;
        Ok(
            json!({"exit_code": o.exit_code, "stdout": self.sc.scrub(&o.stdout), "stderr": self.sc.scrub(&o.stderr), "wall_ms": o.wall_ms, "timed_out": o.timed_out}),
        )
    }
    fn run_s1(&self, op: &str, v: &Value) -> ToolRes {
        let c = self
            .s1
            .as_ref()
            .ok_or(("system1_unconfigured", "no system1 role".into()))?;
        let res = if op == "models_classify" {
            let arr = v
                .get("items")
                .and_then(Value::as_array)
                .ok_or(("missing_arg", "items required".into()))?;
            let items: Vec<String> = arr
                .iter()
                .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                .collect();
            block_on(c.classify(vstr(v, "label").unwrap_or("triage"), &items, None))
        } else {
            block_on(c.extract(
                vstr(v, "schema").unwrap_or("clusters"),
                vstr(v, "text").unwrap_or(""),
                None,
            ))
        };
        res.map_err(|e| ("system1_error", e.to_string()))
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
const JS_PRELUDE: &str = r#"(()=>{const __hc=globalThis.__host_call,__cl=globalThis.__console_log,__jp=JSON.parse,__js=JSON.stringify;delete globalThis.__host_call;delete globalThis.__console_log;const __i=(o,a)=>__jp(__hc(o,__js(a||{})));globalThis.tools=Object.freeze({read_file:a=>__i("read_file",a),read_files_batch:a=>__i("read_files_batch",a),write_file:a=>__i("write_file",a),run_cmd:a=>__i("run_cmd",a),search_tools:a=>__i("search_tools",a),compact_now:a=>__i("compact_now",a)});globalThis.models=Object.freeze({classify:a=>__i("models_classify",a),extract:a=>__i("models_extract",a)});globalThis.console=Object.freeze({log:(...x)=>__cl(x.map(v=>typeof v==="string"?v:__js(v)).join(" "))});})();"#;

impl CodemodeEngine {
    pub fn new(cfg: CodemodeConfig, reg: McpRegistry, s1: Option<System1Client>) -> Result<Self> {
        let host = Arc::new(HostCtx {
            ws: cfg.workspace_root.clone(),
            allow: cfg.write_paths.clone(),
            cap: cfg.host_cmd_timeout_cap_s,
            sc: SecretScrubber::new()?,
            reg,
            s1,
        });
        Ok(Self { cfg, host })
    }
    pub fn read_files_batch_confined(
        &self,
        paths: &[String],
        max_bytes_per_file: usize,
    ) -> Result<Vec<(String, String)>> {
        read_files_batch_inner(&self.host.ws, &self.host.sc, paths, max_bytes_per_file)
            .map_err(|(code, msg)| EviternError::Runtime(format!("{code}: {msg}")))
    }
    pub fn eval_script(&self, code: &str) -> Result<CodemodeResult> {
        let (t0, tmo) = (Instant::now(), self.cfg.script_timeout_ms);
        let rt = Runtime::new().map_err(|e| rt_err("quickjs init", e))?;
        rt.set_memory_limit(self.cfg.vm_memory_limit_bytes);
        rt.set_interrupt_handler(Some(Box::new(move || {
            t0.elapsed() >= Duration::from_millis(tmo)
        })));
        let ctx = Context::full(&rt).map_err(|e| rt_err("quickjs ctx", e))?;
        let host = Arc::clone(&self.host);
        let logs = std::rc::Rc::new(std::cell::RefCell::new((
            Vec::<String>::new(),
            0usize,
            false,
        )));
        let logs_cb = std::rc::Rc::clone(&logs);
        let mut user_script = String::with_capacity(code.len() + 33);
        user_script.push_str("JSON.stringify((()=>{");
        user_script.push_str(code);
        user_script.push_str("\n})()??null);");
        let out: std::result::Result<String, String> = ctx.with(|c| {
            let g = c.globals();
            let hc = Function::new(c.clone(), move |op: String, raw: String| -> String {
                serde_json::from_str::<Value>(&raw).map_or_else(
                    |e| {
                        json!({"ok":false,"error":{"code":"invalid_json","message":e.to_string()}})
                            .to_string()
                    },
                    |v| host.dispatch(&op, &v),
                )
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
                .map_err(|e| format!("quickjs prelude: {e}"))?;
            let v = c
                .eval::<rquickjs::Value, _>(user_script)
                .map_err(|e| format!("quickjs eval: {e}"))?;
            v.as_string()
                .and_then(|s| s.to_string().ok())
                .ok_or_else(|| "non-JSON script result".into())
        });
        let raw_logs = logs.take().0;
        let (console_lines, wall_ms) = (
            raw_logs
                .into_iter()
                .map(|l| self.host.sc.scrub_cow(&l).into_owned())
                .collect(),
            t0.elapsed().as_millis() as u64,
        );
        let (ok, value) = match out {
            Ok(r) => (true, serde_json::from_str(&r).unwrap_or(Value::String(r))),
            Err(e) => (false, json!({"error": e})),
        };
        Ok(CodemodeResult {
            ok,
            value,
            console_lines,
            wall_ms,
        })
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn read_files_batch_inner(
    ws: &Path,
    sc: &SecretScrubber,
    paths: &[String],
    max_bytes_per_file: usize,
) -> std::result::Result<Vec<(String, String)>, (&'static str, String)> {
    if paths.len() > MAX_BATCH_FILES {
        return Err((
            "batch_too_large",
            format!("batch exceeds {MAX_BATCH_FILES} files"),
        ));
    }
    let cws = std::fs::canonicalize(ws).map_err(|e| ("path_denied", e.to_string()))?;
    let mut resolved = BTreeMap::new();
    let mut seen_canon = std::collections::HashSet::new();
    for raw in paths {
        let (full, norm) =
            resolve_confined_cws(&cws, raw, false).map_err(|m| ("path_denied", m))?;
        if seen_canon.insert(full.clone()) {
            resolved.entry(norm).or_insert(full);
        }
    }
    let mut out = Vec::with_capacity(resolved.len());
    let mut total_bytes = 0usize;
    let per_file_cap = (max_bytes_per_file as u64).min(MAX_READ_FILE_BYTES);
    for (norm, full) in resolved {
        let f = std::fs::File::open(&full).map_err(|e| ("io_error", e.to_string()))?;
        let mut buf = Vec::new();
        f.take(per_file_cap.saturating_add(4))
            .read_to_end(&mut buf)
            .map_err(|e| ("io_error", e.to_string()))?;
        let raw_content = String::from_utf8_lossy(&buf);
        let scrubbed = sc.scrub_cow(&raw_content);
        let truncated = truncate_utf8(
            &scrubbed,
            max_bytes_per_file.min(MAX_READ_FILE_BYTES as usize),
        );
        total_bytes = total_bytes.saturating_add(truncated.len());
        if total_bytes > MAX_BATCH_TOTAL_BYTES {
            return Err((
                "batch_too_large",
                format!("batch exceeds {MAX_BATCH_TOTAL_BYTES} total bytes"),
            ));
        }
        out.push((norm, truncated));
    }
    Ok(out)
}

fn resolve_confined(
    ws: &Path,
    rel: &str,
    w: bool,
) -> std::result::Result<(PathBuf, String), String> {
    let cws = std::fs::canonicalize(ws).map_err(|e| e.to_string())?;
    resolve_confined_cws(&cws, rel, w)
}

fn resolve_confined_cws(
    cws: &Path,
    rel: &str,
    w: bool,
) -> std::result::Result<(PathBuf, String), String> {
    let norm = canonical_rel_path(rel).map_err(|e| e.to_string())?;
    let mut cur = cws.to_path_buf();
    for part in norm.split('/') {
        cur.push(part);
        if let Ok(m) = std::fs::symlink_metadata(&cur)
            && m.file_type().is_symlink()
        {
            if w {
                return Err("symlink write refused".into());
            }
            if !std::fs::canonicalize(&cur)
                .map_err(|e| format!("dangling symlink: {e}"))?
                .starts_with(cws)
            {
                return Err("symlink escapes workspace".into());
            }
        }
    }
    let cand = cws.join(&norm);
    if !cand.exists() {
        return Ok((cand, norm));
    }
    let ct = std::fs::canonicalize(&cand).map_err(|e| e.to_string())?;
    ct.starts_with(cws)
        .then_some((ct, norm))
        .ok_or_else(|| "path escapes workspace".into())
}

fn snap_tree(root: &Path) -> BTreeMap<String, (u64, u128)> {
    let mut m = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, u128)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if md.is_dir() && e.file_name() != ".git" {
                walk(base, &p, out);
            } else if !md.is_dir()
                && let Ok(rel) = p.strip_prefix(base)
                && let Some(s) = rel.to_str()
            {
                let mt = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                out.insert(s.replace('\\', "/"), (md.len(), mt));
            }
        }
    }
    walk(root, root, &mut m);
    for rel in [".git/config", ".git/HEAD"] {
        let p = root.join(rel);
        if let Ok(md) = std::fs::symlink_metadata(&p)
            && !md.is_dir()
        {
            let mt = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            m.insert(rel.into(), (md.len(), mt));
        }
    }
    let hooks = root.join(".git/hooks");
    if hooks.is_dir() {
        walk(root, &hooks, &mut m);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread")]
    async fn codemode_no_throw_envelopes_preserve_sibling_results_on_partial_failure() -> Result<()>
    {
        let tmp = std::env::temp_dir().join(format!("evitern_cm_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(tmp.join("src/ok.txt"), "hello")?;
        let mut cfg = CodemodeConfig::for_workspace(tmp.clone());
        cfg.write_paths = vec!["src".into()];
        let engine = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?, None)?;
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
}
