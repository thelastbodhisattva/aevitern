use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use rquickjs::{Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use evitern_core::{
    EviternError, McpRegistry, ProviderConfig, Result, RoleBinding, SecretScrubber,
    canonical_rel_path, is_path_allowed,
};

use crate::process::{DeadlineWatch, run_isolated_command};
use crate::transport::{ChatMessage, LlmRequest, LlmTransport};

#[derive(Debug, Clone)]
pub struct CodemodeConfig {
    pub workspace_root: PathBuf,
    pub write_paths: Vec<String>,
    pub host_cmd_timeout_cap_s: u64,
    pub vm_memory_limit_bytes: usize,
    pub script_timeout_ms: u64,
}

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodemodeResult {
    pub ok: bool,
    pub value: serde_json::Value,
    pub console_lines: Vec<String>,
    pub wall_ms: u64,
}

#[derive(Debug, Clone)]
pub struct System1Client {
    transport: LlmTransport,
    provider: ProviderConfig,
    role: RoleBinding,
    api_key: Option<String>,
    semaphore: Arc<Semaphore>,
}

impl System1Client {
    pub fn new(
        transport: LlmTransport,
        provider: ProviderConfig,
        role: RoleBinding,
        api_key: Option<String>,
        max_c: usize,
    ) -> Self {
        Self {
            transport,
            provider,
            role,
            api_key,
            semaphore: Arc::new(Semaphore::new(max_c.clamp(1, 4))),
        }
    }
    pub async fn classify(
        &self,
        label: &str,
        items: &[String],
        dl: Option<&DeadlineWatch>,
    ) -> Result<serde_json::Value> {
        let l = label.to_ascii_lowercase();
        if l.contains("final code verif") || l.contains("approve patch") || l.contains("stage b") {
            return Err(EviternError::ProtocolGuard(
                "System-1 classify is triage-only, never final verification".into(),
            ));
        }
        let body = items
            .iter()
            .enumerate()
            .map(|(i, s)| format!("[{i}] {}", s.chars().take(240).collect::<String>()))
            .collect::<Vec<_>>()
            .join("\n");
        self.call(
            "Fast System-1 triage classifier. Return JSON only.",
            format!("Triage: {label}\n{body}"),
            dl,
        )
        .await
    }
    pub async fn extract(
        &self,
        hint: &str,
        blob: &str,
        dl: Option<&DeadlineWatch>,
    ) -> Result<serde_json::Value> {
        self.call(
            "Extract compact JSON root-cause clusters only.",
            format!(
                "Schema: {hint}\n{}",
                blob.chars().take(16_000).collect::<String>()
            ),
            dl,
        )
        .await
    }
    async fn call(
        &self,
        sys: &str,
        user: String,
        dl: Option<&DeadlineWatch>,
    ) -> Result<serde_json::Value> {
        let _p = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| EviternError::Runtime(format!("semaphore: {e}")))?;
        let mut req = LlmRequest::simple(
            vec![
                ChatMessage {
                    role: "system".into(),
                    content: sys.into(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: user,
                },
            ],
            512,
            false,
        );
        req.temperature = Some(0.0);
        let resp = self
            .transport
            .send(
                &self.provider,
                &self.role,
                self.api_key.as_deref(),
                &req,
                dl,
            )
            .await?;
        Ok(
            serde_json::json!({"raw": resp.text, "usage": resp.usage, "wall_ms": (resp.throughput.total_wall_s * 1_000.0) as u64}),
        )
    }
}

pub struct CodemodeEngine {
    config: CodemodeConfig,
    scrubber: SecretScrubber,
    mcp_registry: McpRegistry,
    system1: Option<System1Client>,
}

impl std::fmt::Debug for CodemodeEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodemodeEngine")
            .field("workspace_root", &self.config.workspace_root)
            .finish()
    }
}

impl CodemodeEngine {
    pub fn new(
        config: CodemodeConfig,
        mcp_registry: McpRegistry,
        system1: Option<System1Client>,
    ) -> Result<Self> {
        Ok(Self {
            config,
            scrubber: SecretScrubber::new()?,
            mcp_registry,
            system1,
        })
    }

    pub fn eval_script(&self, code: &str) -> Result<CodemodeResult> {
        let started = Instant::now();
        let rt = Runtime::new().map_err(|e| EviternError::Runtime(format!("quickjs init: {e}")))?;
        rt.set_memory_limit(self.config.vm_memory_limit_bytes);
        let tmo = self.config.script_timeout_ms;
        rt.set_interrupt_handler(Some(Box::new(move || {
            started.elapsed() >= Duration::from_millis(tmo)
        })));
        let ctx =
            Context::full(&rt).map_err(|e| EviternError::Runtime(format!("quickjs ctx: {e}")))?;
        let (ws, allow, cap, sc, reg, s1) = (
            self.config.workspace_root.clone(),
            self.config.write_paths.clone(),
            self.config.host_cmd_timeout_cap_s,
            self.scrubber,
            self.mcp_registry.clone(),
            self.system1.clone(),
        );
        let (tx, rx) = std::sync::mpsc::channel::<String>();

        let eval_out: std::result::Result<String, String> = ctx.with(|ctx| {
            let g = ctx.globals();
            let hc = Function::new(ctx.clone(), move |op: String, raw: String| -> String {
                match serde_json::from_str::<serde_json::Value>(&raw) {
                    Ok(v) => dispatch_host(&op, &v, &ws, &allow, cap, &sc, &reg, s1.as_ref()),
                    Err(e) => err_env("invalid_json", &e.to_string(), None),
                }
            }).map_err(|e| format!("bind host: {e}"))?;
            let lf = Function::new(ctx.clone(), move |line: String| { let _ = tx.send(line); }).map_err(|e| format!("bind log: {e}"))?;
            g.set("__host_call", hc).map_err(|e| format!("set host: {e}"))?;
            g.set("__console_log", lf).map_err(|e| format!("set log: {e}"))?;
            let wrapped = format!(
                r#"const __i=(o,a)=>JSON.parse(__host_call(o,JSON.stringify(a||{{}})));
const tools={{read_file:a=>__i("read_file",a),write_file:a=>__i("write_file",a),run_cmd:a=>__i("run_cmd",a),search_tools:a=>__i("search_tools",a),compact_now:a=>__i("compact_now",a)}};
const models={{classify:a=>__i("models_classify",a),extract:a=>__i("models_extract",a)}};
const console={{log:(...x)=>__console_log(x.map(v=>typeof v==="string"?v:JSON.stringify(v)).join(" "))}};
JSON.stringify((()=>{{{code}}})()??null);"#
            );
            match ctx.eval::<rquickjs::Value, _>(wrapped) {
                Ok(v) => v.as_string().and_then(|s| s.to_string().ok()).ok_or_else(|| "non-JSON script result".into()),
                Err(e) => Err(format!("quickjs eval: {e}")),
            }
        });
        let console_lines = rx.try_iter().map(|l| self.scrubber.scrub(&l)).collect();
        let wall_ms = started.elapsed().as_millis() as u64;
        Ok(match eval_out {
            Ok(raw) => CodemodeResult {
                ok: true,
                value: serde_json::from_str(&raw).unwrap_or(serde_json::Value::String(raw)),
                console_lines,
                wall_ms,
            },
            Err(e) => CodemodeResult {
                ok: false,
                value: serde_json::json!({"error": e}),
                console_lines,
                wall_ms,
            },
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "dispatches QuickJS host bindings"
)]
fn dispatch_host(
    op: &str,
    v: &serde_json::Value,
    ws: &Path,
    allow: &[String],
    cap: u64,
    sc: &SecretScrubber,
    reg: &McpRegistry,
    s1: Option<&System1Client>,
) -> String {
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str);
    match op {
        "read_file" => match s("path") {
            None => err_env("missing_arg", "path required", None),
            Some(rel) => match resolve_confined(ws, rel, false) {
                Err(m) => err_env("path_denied", &m, Some(rel)),
                Ok((full, _)) => match std::fs::read_to_string(&full) {
                    Ok(c) => {
                        let cl = sc.scrub(&c);
                        ok_env(serde_json::json!({"content": cl, "bytes": cl.len()}))
                    }
                    Err(e) => err_env("io_error", &e.to_string(), Some(rel)),
                },
            },
        },
        "write_file" => match (s("path"), s("content")) {
            (Some(rel), Some(content)) => match resolve_confined(ws, rel, true) {
                Err(m) => err_env("path_denied", &m, Some(rel)),
                Ok((_, norm)) if !is_path_allowed(&norm, allow) => {
                    err_env("write_path_denied", "outside write_paths", Some(rel))
                }
                Ok((full, _)) => {
                    if let Some(p) = full.parent() {
                        let _ = std::fs::create_dir_all(p);
                    }
                    let cl = sc.scrub(content);
                    match std::fs::write(&full, &cl) {
                        Ok(()) => ok_env(serde_json::json!({"bytes": cl.len()})),
                        Err(e) => err_env("io_error", &e.to_string(), Some(rel)),
                    }
                }
            },
            _ => err_env("missing_arg", "path and content required", None),
        },
        "run_cmd" => match s("command") {
            None => err_env("missing_arg", "command required", None),
            Some(cmd) => {
                let tmo = v
                    .get("timeout_s")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(60);
                let restricted = !allow.iter().any(|a| a.trim() == "*");
                let before = if restricted {
                    snap_tree(ws)
                } else {
                    BTreeMap::new()
                };
                let res = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(run_isolated_command(cmd, ws, tmo, cap, None))
                });
                if restricted {
                    let mut bad = Vec::new();
                    for (rel, meta) in snap_tree(ws) {
                        if before.get(&rel) != Some(&meta) && !is_path_allowed(&rel, allow) {
                            if !before.contains_key(&rel) {
                                let _ = std::fs::remove_file(ws.join(&rel));
                            }
                            bad.push(rel);
                        }
                    }
                    if !bad.is_empty() {
                        return err_env(
                            "write_path_denied",
                            "run_cmd modified disallowed paths",
                            Some(&bad.join(", ")),
                        );
                    }
                }
                match res {
                    Ok(o) => ok_env(
                        serde_json::json!({"exit_code": o.exit_code, "stdout": sc.scrub(&o.stdout), "stderr": sc.scrub(&o.stderr), "wall_ms": o.wall_ms, "timed_out": o.timed_out}),
                    ),
                    Err(e) => err_env("exec_error", &e.to_string(), None),
                }
            }
        },
        "search_tools" => ok_env(
            serde_json::json!({"hits": reg.tool_search(s("query").unwrap_or(""), v.get("limit").and_then(serde_json::Value::as_u64).map_or(8, |x| x as usize))}),
        ),
        "compact_now" => ok_env(serde_json::json!({"scheduled": true, "note": v.get("note")})),
        "models_classify" | "models_extract" => match s1 {
            None => err_env("system1_unconfigured", "no system1 role", None),
            Some(c) => {
                let res = if op == "models_classify" {
                    let Some(arr) = v.get("items").and_then(serde_json::Value::as_array) else {
                        return err_env("missing_arg", "items required", None);
                    };
                    let items: Vec<String> = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                        .collect();
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(c.classify(
                            s("label").unwrap_or("triage"),
                            &items,
                            None,
                        ))
                    })
                } else {
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(c.extract(
                            s("schema").unwrap_or("clusters"),
                            s("text").unwrap_or(""),
                            None,
                        ))
                    })
                };
                match res {
                    Ok(x) => ok_env(x),
                    Err(e) => err_env("system1_error", &e.to_string(), None),
                }
            }
        },
        other => err_env("unknown_tool", &format!("unknown tool '{other}'"), None),
    }
}

/// Canonical workspace + symlink escape confinement (fixes INV-17).
fn resolve_confined(
    ws: &Path,
    rel: &str,
    for_write: bool,
) -> std::result::Result<(PathBuf, String), String> {
    let norm = canonical_rel_path(rel).map_err(|e| e.to_string())?;
    let canon_ws = std::fs::canonicalize(ws).map_err(|e| e.to_string())?;
    let mut cur = canon_ws.clone();
    for part in norm.split('/') {
        cur.push(part);
        if let Ok(m) = std::fs::symlink_metadata(&cur)
            && m.file_type().is_symlink()
        {
            if for_write {
                return Err("symlink write refused".into());
            }
            let target =
                std::fs::canonicalize(&cur).map_err(|e| format!("dangling symlink: {e}"))?;
            if !target.starts_with(&canon_ws) {
                return Err("symlink escapes workspace".into());
            }
        }
    }
    let cand = canon_ws.join(&norm);
    if cand.exists() {
        let ct = std::fs::canonicalize(&cand).map_err(|e| e.to_string())?;
        if !ct.starts_with(&canon_ws) {
            return Err("path escapes workspace".into());
        }
        Ok((ct, norm))
    } else {
        Ok((cand, norm))
    }
}

fn snap_tree(root: &Path) -> BTreeMap<String, (u64, u128)> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, u128)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if m.is_dir() {
                if e.file_name() != ".git" {
                    walk(base, &p, out);
                }
            } else if let Ok(rel) = p.strip_prefix(base)
                && let Some(s) = rel.to_str()
            {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                out.insert(s.replace('\\', "/"), (m.len(), mt));
            }
        }
    }
    let mut m = BTreeMap::new();
    walk(root, root, &mut m);
    m
}

fn ok_env(data: serde_json::Value) -> String {
    serde_json::json!({"ok": true, "data": data}).to_string()
}
fn err_env(code: &str, msg: &str, detail: Option<&str>) -> String {
    serde_json::json!({"ok": false, "error": {"code": code, "message": msg, "detail": detail}})
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use evitern_core::unique_id;

    #[tokio::test(flavor = "multi_thread")]
    async fn codemode_no_throw_envelopes_preserve_sibling_results_on_partial_failure() -> Result<()>
    {
        let tmp = std::env::temp_dir().join(format!("evitern_cm_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(tmp.join("src/ok.txt"), "hello")?;
        let mut cfg = CodemodeConfig::for_workspace(tmp.clone());
        cfg.write_paths = vec!["src".into()];
        let engine = CodemodeEngine::new(cfg, McpRegistry::new(128_000)?, None)?;
        let res = engine.eval_script(r#"return {a:tools.read_file({path:"src/ok.txt"}).ok,b:tools.read_file({path:"../etc/passwd"}).ok,c:tools.write_file({path:"out.txt",content:"x"}).ok};"#)?;
        assert!(
            res.ok && res.value["a"] == true && res.value["b"] == false && res.value["c"] == false
        );
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
