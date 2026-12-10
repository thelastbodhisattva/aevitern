use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::{Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use evitern_core::{
    EviternError, McpRegistry, ProviderConfig, Result, RoleBinding, SecretScrubber,
};

use crate::process::{DeadlineWatch, run_isolated_command};
use crate::transport::{ChatMessage, LlmRequest, LlmTransport};

/// Immutable QuickJS `codemode` schema exposed to models (single fixed tool definition).
pub fn immutable_codemode_tool_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "codemode",
            "description": "Execute a short JS program over tools.* and models.*. Every host binding returns { ok: true, data } | { ok: false, error: { code, message, detail? } } without throwing.",
            "parameters": {
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "JavaScript body executed inside QuickJS sandbox returning a JSON-serializable result."
                    }
                },
                "required": ["code"],
                "additionalProperties": false
            }
        }
    })
}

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
            write_paths: vec!["*".to_owned()],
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

/// Semaphore-bounded System-1 client (`models.classify` / `models.extract`) strictly for
/// mid-run high-fanout triage (filtering 20+ noisy hits or clustering >8 KB failure logs).
/// Explicitly refuses final code verification prompts.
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
        max_concurrency: usize,
    ) -> Self {
        Self {
            transport,
            provider,
            role,
            api_key,
            semaphore: Arc::new(Semaphore::new(max_concurrency.clamp(1, 4))),
        }
    }

    pub async fn classify(
        &self,
        task_label: &str,
        items: &[String],
        deadline: Option<&DeadlineWatch>,
    ) -> Result<serde_json::Value> {
        let lower = task_label.to_ascii_lowercase();
        if lower.contains("final code verif")
            || lower.contains("approve patch")
            || lower.contains("stage b")
        {
            return Err(EviternError::ProtocolGuard(
                "System-1 models.classify is strictly for mid-run triage, NEVER final code verification"
                    .to_owned(),
            ));
        }
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| EviternError::Runtime(format!("system1 semaphore closed: {e}")))?;
        let prompt = format!(
            "Triage task: {task_label}\nClassify/filter the following {} items and return compact JSON array of relevant indices + brief labels:\n{}",
            items.len(),
            items
                .iter()
                .enumerate()
                .map(|(i, s)| format!("[{i}] {}", s.chars().take(240).collect::<String>()))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let req = LlmRequest {
            messages: vec![
                ChatMessage {
                    role: "system".to_owned(),
                    content: "You are a fast System-1 triage classifier. Return valid JSON only."
                        .to_owned(),
                },
                ChatMessage {
                    role: "user".to_owned(),
                    content: prompt,
                },
            ],
            tools: None,
            prompt_cache_key: None,
            max_tokens: 512,
            temperature: Some(0.0),
            top_p: None,
            stream: false,
            prior_reasoning: Vec::new(),
            retry_bump: false,
        };
        let resp = self
            .transport
            .send(
                &self.provider,
                &self.role,
                self.api_key.as_deref(),
                &req,
                deadline,
            )
            .await?;
        Ok(serde_json::json!({
            "raw": resp.text,
            "usage": resp.usage,
            "wall_ms": (resp.throughput.total_wall_s * 1_000.0) as u64
        }))
    }

    pub async fn extract(
        &self,
        schema_hint: &str,
        blob: &str,
        deadline: Option<&DeadlineWatch>,
    ) -> Result<serde_json::Value> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| EviternError::Runtime(format!("system1 semaphore closed: {e}")))?;
        let req = LlmRequest {
            messages: vec![
                ChatMessage {
                    role: "system".to_owned(),
                    content: "Extract structured root-cause clusters as compact JSON only."
                        .to_owned(),
                },
                ChatMessage {
                    role: "user".to_owned(),
                    content: format!(
                        "Schema: {schema_hint}\nInput:\n{}",
                        blob.chars().take(16_000).collect::<String>()
                    ),
                },
            ],
            tools: None,
            prompt_cache_key: None,
            max_tokens: 512,
            temperature: Some(0.0),
            top_p: None,
            stream: false,
            prior_reasoning: Vec::new(),
            retry_bump: false,
        };
        let resp = self
            .transport
            .send(
                &self.provider,
                &self.role,
                self.api_key.as_deref(),
                &req,
                deadline,
            )
            .await?;
        Ok(serde_json::json!({
            "raw": resp.text,
            "usage": resp.usage,
            "wall_ms": (resp.throughput.total_wall_s * 1_000.0) as u64
        }))
    }
}

/// Real QuickJS sandbox engine executing JS scripts over `tools.*` with MiniMax PTC no-throw
/// structured envelopes `{ ok: true, data } | { ok: false, error: { code, message, detail? } }`.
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
            .field("has_system1", &self.system1.is_some())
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

    /// Compact TypeScript signatures for core + deferred MCP tools (never bloated JSON Schemas).
    pub fn compact_ts_signatures(&self, query: &str, limit: usize) -> String {
        let mut lines = vec![
            "declare namespace tools {".to_owned(),
            "  type Res<T> = { ok: true; data: T } | { ok: false; error: { code: string; message: string; detail?: string } };".to_owned(),
            "  function read_file(args: { path: string }): Res<{ content: string; bytes: number }>;".to_owned(),
            "  function write_file(args: { path: string; content: string }): Res<{ bytes: number }>;".to_owned(),
            "  function run_cmd(args: { command: string; timeout_s?: number }): Res<{ exit_code: number; stdout: string; stderr: string; wall_ms: number }>;".to_owned(),
            "  function search_tools(args: { query: string; limit?: number }): Res<{ signatures: string }>;".to_owned(),
            "  function compact_now(args?: { note?: string }): Res<{ scheduled: boolean }>;".to_owned(),
            "  function zoom(args: { id: number; n: number }): Res<{ text: string }>;".to_owned(),
        ];
        if !query.trim().is_empty() {
            for hit in self.mcp_registry.tool_search(query, limit) {
                lines.push(format!(
                    "  // mcp:{}\n  function {};",
                    hit.server, hit.ts_signature
                ));
            }
        }
        lines.push("}".to_owned());
        lines.join("\n")
    }

    pub fn eval_script(&self, code: &str) -> Result<CodemodeResult> {
        let started = Instant::now();
        let rt = Runtime::new().map_err(|e| EviternError::Runtime(format!("quickjs init: {e}")))?;
        rt.set_memory_limit(self.config.vm_memory_limit_bytes);
        let timeout_ms = self.config.script_timeout_ms;
        let start_copy = started;
        rt.set_interrupt_handler(Some(Box::new(move || {
            start_copy.elapsed() >= Duration::from_millis(timeout_ms)
        })));
        let ctx =
            Context::full(&rt).map_err(|e| EviternError::Runtime(format!("quickjs ctx: {e}")))?;

        let workspace = self.config.workspace_root.clone();
        let allowlist = self.config.write_paths.clone();
        let host_cap_s = self.config.host_cmd_timeout_cap_s;
        let scrubber = self.scrubber.clone();
        let mcp_reg = self.mcp_registry.clone();
        let system1 = self.system1.clone();
        let (console_tx, console_rx) = std::sync::mpsc::channel::<String>();

        let eval_out: std::result::Result<String, String> = ctx.with(|ctx| {
            let globals = ctx.globals();

            let host_call = Function::new(ctx.clone(), move |op: String, args_json: String| -> String {
                let parsed: serde_json::Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => return err_envelope("invalid_json", &e.to_string(), None),
                };
                match op.as_str() {
                    "read_file" => {
                        let Some(rel) = parsed.get("path").and_then(serde_json::Value::as_str) else {
                            return err_envelope("missing_arg", "path is required", None);
                        };
                        if rel.contains("..") || rel.starts_with('/') {
                            return err_envelope("path_denied", "relative workspace path required", Some(rel));
                        }
                        let full = workspace.join(rel);
                        match std::fs::read_to_string(&full) {
                            Ok(content) => {
                                let clean = scrubber.scrub(&content);
                                let bytes = clean.len();
                                ok_envelope(serde_json::json!({"content": clean, "bytes": bytes}))
                            }
                            Err(e) => err_envelope("io_error", &e.to_string(), Some(rel)),
                        }
                    }
                    "write_file" => {
                        let Some(rel) = parsed.get("path").and_then(serde_json::Value::as_str) else {
                            return err_envelope("missing_arg", "path is required", None);
                        };
                        let Some(content) = parsed.get("content").and_then(serde_json::Value::as_str) else {
                            return err_envelope("missing_arg", "content is required", None);
                        };
                        let norm_rel = rel.trim_start_matches("./").replace('\\', "/");
                        if norm_rel.is_empty()
                            || norm_rel.starts_with('/')
                            || norm_rel.split('/').any(|seg| seg == "..")
                        {
                            return err_envelope("path_denied", "path escapes workspace", Some(rel));
                        }
                        let allowed = !allowlist.is_empty()
                            && allowlist.iter().any(|raw_a| {
                                let a = raw_a
                                    .trim_start_matches("./")
                                    .replace('\\', "/")
                                    .trim_end_matches('/')
                                    .to_owned();
                                a == "*" || norm_rel == a || (!a.is_empty() && norm_rel.starts_with(&format!("{a}/")))
                            });
                        if !allowed {
                            return err_envelope("write_path_denied", "path outside write_paths allowlist", Some(rel));
                        }
                        let full = workspace.join(rel);
                        if let Some(p) = full.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let clean = scrubber.scrub(content);
                        match std::fs::write(&full, &clean) {
                            Ok(()) => ok_envelope(serde_json::json!({"bytes": clean.len()})),
                            Err(e) => err_envelope("io_error", &e.to_string(), Some(rel)),
                        }
                    }
                    "run_cmd" => {
                        let Some(command) = parsed.get("command").and_then(serde_json::Value::as_str) else {
                            return err_envelope("missing_arg", "command is required", None);
                        };
                        let timeout_s = parsed
                            .get("timeout_s")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(60);
                        let res = tokio::task::block_in_place(|| {
                            tokio::runtime::Handle::current().block_on(run_isolated_command(
                                command,
                                &workspace,
                                timeout_s,
                                host_cap_s,
                                None,
                            ))
                        });
                        match res {
                            Ok(o) => ok_envelope(serde_json::json!({
                                "exit_code": o.exit_code,
                                "stdout": scrubber.scrub(&o.stdout),
                                "stderr": scrubber.scrub(&o.stderr),
                                "wall_ms": o.wall_ms,
                                "timed_out": o.timed_out
                            })),
                            Err(e) => err_envelope("exec_error", &e.to_string(), None),
                        }
                    }
                    "search_tools" => {
                        let q = parsed.get("query").and_then(serde_json::Value::as_str).unwrap_or("");
                        let limit = parsed
                            .get("limit")
                            .and_then(serde_json::Value::as_u64)
                            .map_or(8, |v| v as usize);
                        let hits = mcp_reg.tool_search(q, limit);
                        ok_envelope(serde_json::json!({"hits": hits}))
                    }
                    "compact_now" => {
                        let note = parsed.get("note").and_then(serde_json::Value::as_str);
                        ok_envelope(serde_json::json!({"scheduled": true, "note": note}))
                    }
                    "models_classify" => {
                        let Some(ref s1) = system1 else {
                            return err_envelope("system1_unconfigured", "no system1 role configured", None);
                        };
                        let label = parsed.get("label").and_then(serde_json::Value::as_str).unwrap_or("triage");
                        let Some(raw_items) = parsed.get("items").and_then(serde_json::Value::as_array) else {
                            return err_envelope("missing_arg", "items array is required for models.classify", None);
                        };
                        let items: Vec<String> = raw_items
                            .iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .collect();
                        let res = tokio::task::block_in_place(|| {
                            tokio::runtime::Handle::current().block_on(s1.classify(label, &items, None))
                        });
                        match res {
                            Ok(v) => ok_envelope(v),
                            Err(e) => err_envelope("system1_error", &e.to_string(), None),
                        }
                    }
                    "models_extract" => {
                        let Some(ref s1) = system1 else {
                            return err_envelope("system1_unconfigured", "no system1 role configured", None);
                        };
                        let hint = parsed.get("schema").and_then(serde_json::Value::as_str).unwrap_or("clusters");
                        let blob = parsed.get("text").and_then(serde_json::Value::as_str).unwrap_or("");
                        let res = tokio::task::block_in_place(|| {
                            tokio::runtime::Handle::current().block_on(s1.extract(hint, blob, None))
                        });
                        match res {
                            Ok(v) => ok_envelope(v),
                            Err(e) => err_envelope("system1_error", &e.to_string(), None),
                        }
                    }
                    other => err_envelope("unknown_tool", &format!("unknown host tool '{other}'"), None),
                }
            })
            .map_err(|e| format!("bind __host_call: {e}"))?;

            let log_fn = Function::new(ctx.clone(), move |line: String| {
                let _ = console_tx.send(line);
            })
            .map_err(|e| format!("bind __console_log: {e}"))?;

            globals
                .set("__host_call", host_call)
                .map_err(|e| format!("set __host_call: {e}"))?;
            globals
                .set("__console_log", log_fn)
                .map_err(|e| format!("set __console_log: {e}"))?;

            let preamble = r#"
                const __invoke = (op, args) => JSON.parse(__host_call(op, JSON.stringify(args || {})));
                const tools = {
                    read_file: (args) => __invoke("read_file", args),
                    write_file: (args) => __invoke("write_file", args),
                    run_cmd: (args) => __invoke("run_cmd", args),
                    search_tools: (args) => __invoke("search_tools", args),
                    compact_now: (args) => __invoke("compact_now", args),
                };
                const models = {
                    classify: (args) => __invoke("models_classify", args),
                    extract: (args) => __invoke("models_extract", args),
                };
                const console = {
                    log: (...a) => __console_log(a.map(x => typeof x === "string" ? x : JSON.stringify(x)).join(" ")),
                    warn: (...a) => __console_log("[warn] " + a.join(" ")),
                    error: (...a) => __console_log("[err] " + a.join(" ")),
                };
            "#;
            ctx.eval::<(), _>(preamble)
                .map_err(|e| format!("preamble failed: {e}"))?;

            let wrapped = format!("JSON.stringify((function() {{\n{code}\n}})())");
            match ctx.eval::<rquickjs::Value, _>(wrapped) {
                Ok(val) => {
                    if let Some(s) = val.as_string().and_then(|js| js.to_string().ok()) {
                        Ok(s)
                    } else {
                        Ok("null".to_owned())
                    }
                }
                Err(e) => Err(format!("script error: {e}")),
            }
        });

        let console_lines: Vec<String> = console_rx.try_iter().collect();
        let wall_ms = started.elapsed().as_millis() as u64;
        match eval_out {
            Ok(json_str) => {
                let value = serde_json::from_str(&json_str)
                    .unwrap_or_else(|_| serde_json::Value::String(json_str));
                Ok(CodemodeResult {
                    ok: true,
                    value,
                    console_lines,
                    wall_ms,
                })
            }
            Err(msg) => Ok(CodemodeResult {
                ok: false,
                value: serde_json::json!({ "error": msg }),
                console_lines,
                wall_ms,
            }),
        }
    }
}

fn ok_envelope(data: serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "data": data }).to_string()
}

fn err_envelope(code: &str, message: &str, detail: Option<&str>) -> String {
    let mut err = serde_json::Map::new();
    err.insert(
        "code".to_owned(),
        serde_json::Value::String(code.to_owned()),
    );
    err.insert(
        "message".to_owned(),
        serde_json::Value::String(message.to_owned()),
    );
    if let Some(d) = detail {
        err.insert("detail".to_owned(), serde_json::Value::String(d.to_owned()));
    }
    serde_json::json!({ "ok": false, "error": err }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn codemode_no_throw_envelopes_preserve_sibling_results_on_partial_failure() -> Result<()>
    {
        let tmp = std::env::temp_dir().join(format!("evitern_cm_{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp)?;
        std::fs::write(tmp.join("hello.txt"), "rust-ok")?;

        let cfg = CodemodeConfig::for_workspace(tmp.clone());
        let reg = McpRegistry::new(128_000)?;
        let engine = CodemodeEngine::new(cfg, reg, None)?;

        let res = engine.eval_script(
            r#"
            const bad = tools.read_file({ path: "does_not_exist.txt" });
            const good = tools.read_file({ path: "hello.txt" });
            console.log("batch finished");
            return { bad_ok: bad.ok, bad_code: bad.error.code, good_ok: good.ok, text: good.data.content };
            "#,
        )?;
        assert!(res.ok);
        assert_eq!(res.value["bad_ok"], false);
        assert_eq!(res.value["bad_code"], "io_error");
        assert_eq!(res.value["good_ok"], true);
        assert_eq!(res.value["text"], "rust-ok");
        assert_eq!(res.console_lines, vec!["batch finished".to_owned()]);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
